//! Native Win32 [`PlatformWindow`] implementation with fast-launch HWND creation.

use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::mem;
use std::num::NonZeroIsize;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};

use raw_window_handle::{
    DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, Win32WindowHandle,
    WindowHandle, WindowsDisplayHandle,
};
use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, POINTS, RECT};
use rune_win32::Win32::Graphics::Dwm::{
    DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWINDOWATTRIBUTE, DwmEnableBlurBehindWindow, DwmSetWindowAttribute,
};
use rune_win32::Win32::Graphics::Gdi::{
    ClientToScreen, CreateRectRgn, DeleteObject, InvalidateRgn, RDW_INTERNALPAINT, RedrawWindow,
};
use rune_win32::Win32::System::Threading::GetCurrentProcessId;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetCapture, MAPVK_VK_TO_VSC, MapVirtualKeyW, ReleaseCapture,
    ToUnicode,
    VK_SPACE,
};
use rune_win32::Win32::UI::Input::Touch::{RegisterTouchWindow, TWF_WANTPALM};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW,
    EnableMenuItem, FLASHW_ALL, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO,
    FlashWindowEx, GWLP_HINSTANCE, GetClientRect, GetCursorPos, GetForegroundWindow, GetSystemMenu,
    GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsWindowVisible,
    MF_BYCOMMAND, MFS_DISABLED, MFS_ENABLED, NID_READY, PostMessageW, RegisterClassExW,
    SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SM_CXDRAG, SM_CYDRAG, SM_DIGITIZER,
    SWP_ASYNCWINDOWPOS,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetCursorPos,
    SetForegroundWindow, SetMenuDefaultItem, SetWindowDisplayAffinity, SetWindowPos,
    SetWindowTextW, TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    WM_NCLBUTTONDOWN, WM_SYSCOMMAND, WNDCLASSEXW,
};
use rune_core::com::HResult;

use crate::backend::WindowBackend;
use crate::cursor::Cursor;
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use crate::event::MouseButton;
use crate::event_loop::{ExternalError, NotSupportedError, OsError};
use crate::icon::Icon;
use crate::monitor::MonitorHandle;
use crate::platform::windows::{BackdropType, Color as WinColor, CornerPreference};
use crate::window::{
    CursorGrabMode, Fullscreen, ResizeDirection, Theme, UserAttentionType, WindowAttributes,
    WindowButtons, WindowId, WindowLevel,
};

use super::cursor::{reapply_window_cursor, set_window_cursor, set_window_cursor_visible};
use super::dark_mode::try_theme;
use super::dpi::{dpi_to_scale_factor, enable_non_client_dpi_scaling, hwnd_dpi};
use super::event_loop::{DESTROY_MSG_ID, EventLoopThreadExecutor, Win32ActiveLoop};
use super::fullscreen::{
    apply_fullscreen_transition, restore_exclusive_display_mode, set_skip_taskbar,
};
use super::hooks::{WindowHooks, register_live_window};
use super::icon::{IconType, WinIcon, unset_for_window};
use super::ime::ImeContext;
use super::keyboard::KeyEventBuilder;
use super::monitor::{available_monitors, current_monitor, primary_monitor};
use super::pointer::{pressed_button_bit, should_release_capture};
use super::state::{CursorFlags, MouseProperties, WindowAtomics, WindowFlags, WindowState};
use super::wndproc::{WindowData, public_window_callback};
use super::{
    SendHwnd, WindowArea, decode_wide, encode_wide, get_instance_handle, get_window_long,
    hwnd_to_window_id, is_maximized, is_minimized,
};

/// Live Win32 top-level or owned window.
pub(crate) struct Win32Window {
    window: SendHwnd,
    window_state: Arc<Mutex<WindowState>>,
    atomics: Arc<WindowAtomics>,
    destroyed: Arc<AtomicBool>,
    thread_executor: EventLoopThreadExecutor,
}

impl Win32Window {
    pub(crate) fn new(
        event_loop: &Win32ActiveLoop,
        attributes: WindowAttributes,
    ) -> Result<Self, OsError> {
        let title = encode_wide(&attributes.title);
        let class_name = encode_wide(&attributes.windows.class_name);
        // SAFETY: registers the Win32 window class for `class_name`.
        unsafe { register_window_class(&class_name) };

        let mut flags = WindowFlags::empty();
        flags.set(WindowFlags::MARKER_DECORATIONS, attributes.decorations);
        flags.set(WindowFlags::MARKER_UNDECORATED_SHADOW, attributes.windows.undecorated_shadow);
        flags.set(WindowFlags::ALWAYS_ON_TOP, attributes.window_level == WindowLevel::AlwaysOnTop);
        flags.set(
            WindowFlags::ALWAYS_ON_BOTTOM,
            attributes.window_level == WindowLevel::AlwaysOnBottom,
        );
        flags.set(WindowFlags::NO_BACK_BUFFER, attributes.windows.no_redirection_bitmap);
        flags.set(WindowFlags::MARKER_ACTIVATE, attributes.active);
        flags.set(WindowFlags::TRANSPARENT, attributes.transparent);
        flags.set(WindowFlags::RESIZABLE, attributes.resizable);
        // Fast launch: seed CLOSABLE/MINIMIZABLE/MAXIMIZABLE upfront to avoid extra frame passes.
        flags.set(WindowFlags::CLOSABLE, true);
        flags.set(WindowFlags::MINIMIZABLE, attributes.enabled_buttons.contains(WindowButtons::MINIMIZE));
        flags.set(WindowFlags::MAXIMIZABLE, attributes.enabled_buttons.contains(WindowButtons::MAXIMIZE));
        flags.set(WindowFlags::CLIP_CHILDREN, attributes.windows.clip_children);

        let parent = match attributes.windows.owner {
            Some(owner) => {
                flags.set(WindowFlags::POPUP, true);
                ptr::with_exposed_provenance_mut::<c_void>(owner as usize)
            }
            None => { flags.set(WindowFlags::ON_TASKBAR, true); ptr::null_mut() }
        };
        let menu = attributes.windows.menu.map_or(ptr::null_mut(), |m| ptr::with_exposed_provenance_mut::<c_void>(m as usize));
        let fullscreen = attributes.fullscreen.clone();
        let maximized = attributes.maximized;
        // Fast launch & multi-DPI accuracy: spawn directly at physical `(x, y, w, h)` when provided.
        let (x, y, width, height) = match (attributes.position, attributes.inner_size) {
            (Some(Position::Physical(p)), Some(Size::Physical(s))) => (p.x, p.y, s.width as i32, s.height as i32),
            (Some(Position::Physical(p)), _) => (p.x, p.y, CW_USEDEFAULT, CW_USEDEFAULT),
            _ => (CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT),
        };

        let mut initdata = InitData { event_loop, attributes, window_flags: flags, window: None };
        let (style, ex_style) = flags.to_window_styles();
        // SAFETY: `initdata` stays live on this stack throughout synchronous `WM_NCCREATE`/`WM_CREATE`.
        let handle = unsafe {
            CreateWindowExW(
                ex_style, class_name.as_ptr(), title.as_ptr(), style,
                x, y, width, height, parent, menu,
                get_instance_handle(), (&raw mut initdata).cast::<c_void>(),
            )
        };
        if let Err(panic_err) = event_loop.runner_shared.take_panic_error() {
            std::panic::resume_unwind(panic_err);
        }
        if handle.is_null() { return Err(OsError::new(format!("CreateWindowExW failed: {}", io::Error::last_os_error()))); }
        let win = initdata
            .window
            .ok_or_else(|| OsError::new("CreateWindowExW completed without initializing window"))?;
        if fullscreen.is_some() {
            win.set_fullscreen(fullscreen);
            // SAFETY: activates newly created fullscreen window cleanly without synthetic input.
            unsafe { force_window_active(win.hwnd()) };
        } else if maximized {
            win.set_maximized(true);
        }
        Ok(win)
    }

    #[inline]
    pub(crate) fn hwnd(&self) -> HWND { self.window.raw() }

    #[inline]
    pub(crate) fn is_destroyed(&self) -> bool { self.destroyed.load(Ordering::Acquire) }
    #[inline] pub(crate) fn in_event_loop_thread(&self) -> bool { self.thread_executor.in_event_loop_thread() }
    #[inline] pub(crate) fn set_aspect_ratio_state(&self, ratio: Option<(f32, f32)>) { self.window_state_lock().content_aspect_ratio = ratio; }
    #[inline] pub(crate) fn window_state_lock(&self) -> MutexGuard<'_, WindowState> { self.window_state.lock().unwrap_or_else(|e| e.into_inner()) }

    pub(crate) fn update_flags(&self, mut f: impl FnMut(&mut WindowFlags) + Send + 'static) {
        let window = self.window;
        let state = Arc::clone(&self.window_state);
        self.thread_executor.execute_in_thread(move || {
            WindowState::set_window_flags(state.lock().unwrap_or_else(|e| e.into_inner()), window.raw(), &mut f);
        });
    }

    fn set_dwm_attr<T>(&self, attr: DWMWINDOWATTRIBUTE, val: &T) {
        // SAFETY: `val` is a valid aligned DWM attribute payload of size `size_of::<T>()`.
        crate::win32::ignore(unsafe {
            DwmSetWindowAttribute(self.hwnd(), attr as u32, (val as *const T).cast::<c_void>(), mem::size_of::<T>() as u32)
        });
    }

    fn apply_window_icon(&self, icon: Option<Icon>, icon_type: IconType) {
        let win_icon = icon.and_then(|ic| WinIcon::from_icon(&ic).ok());
        match &win_icon {
            Some(ic) => ic.set_for_window(self.hwnd(), icon_type),
            None => unset_for_window(self.hwnd(), icon_type),
        }
        let retired = {
            let mut state = self.window_state_lock();
            match icon_type {
                IconType::Small => mem::replace(&mut state.window_icon, win_icon),
                IconType::Big => mem::replace(&mut state.taskbar_icon, win_icon),
            }
        };
        drop(retired);
    }

    fn start_os_drag(&self, wparam: usize, defer_caption: bool) {
        let window = self.window;
        let state = Arc::clone(&self.window_state);
        self.thread_executor.execute_in_thread(move || {
            let hwnd = window.raw();
            let threshold = if defer_caption {
                system_drag_threshold()
            } else {
                (0, 0)
            };
            let start = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if defer_caption {
                    let left_held =
                        (guard.mouse.pressed_buttons & pressed_button_bit(MouseButton::Left)) != 0;
                    guard.begin_or_defer_caption_drag(left_held, threshold)
                } else {
                    guard.begin_os_drag_tracking()
                }
            };
            if start {
                // SAFETY: lock is released; `hwnd` belongs to this UI thread.
                unsafe { dispatch_os_drag_unlocked(hwnd, wparam) };
            }
        });
    }
}

/// Normalizes raw `SM_CXDRAG` / `SM_CYDRAG` metrics into non-negative physical-pixel thresholds.
#[inline]
pub(crate) const fn normalize_drag_threshold(cx: i32, cy: i32) -> (u32, u32) {
    (cx.unsigned_abs(), cy.unsigned_abs())
}

/// Queries Win32's `(SM_CXDRAG, SM_CYDRAG)` pointer-drag deadband in physical pixels.
#[inline]
pub(crate) fn system_drag_threshold() -> (u32, u32) {
    // SAFETY: `GetSystemMetrics` is a pure query for documented `SM_C*DRAG` indices.
    unsafe { normalize_drag_threshold(GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) }
}

/// Releases window capture (if still owned) and posts `WM_NCLBUTTONDOWN` to enter an OS move/size
/// loop. Callers must call `WindowState::begin_os_drag_tracking` and drop the `WindowState` lock
/// first so synchronous `WM_CAPTURECHANGED` neither deadlocks nor emits `CaptureLost`.
pub(crate) unsafe fn dispatch_os_drag_unlocked(hwnd: HWND, wparam: usize) {
    let mut pos = POINT::default();
    // SAFETY: packs screen `(x, y)` BY VALUE into `LPARAM` (never a dangling `&POINTS`).
    unsafe {
        crate::win32::ignore(GetCursorPos(&mut pos));
        if should_release_capture(true, hwnd, GetCapture()) {
            crate::win32::ignore(ReleaseCapture());
        }
        let packed = pack_points(POINTS {
            x: pos.x as i16,
            y: pos.y as i16,
        });
        crate::win32::ignore(PostMessageW(hwnd, WM_NCLBUTTONDOWN, wparam, packed));
    }
}

#[cfg(test)]
impl Win32Window {
    pub(crate) fn dummy_for_destroyed_test(hwnd: HWND, destroyed: Arc<AtomicBool>, thread_id: u32) -> Self {
        let ws = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
        let atomics = Arc::clone(&ws.atomics);
        Self {
            window: SendHwnd(hwnd),
            window_state: Arc::new(Mutex::new(ws)),
            atomics,
            destroyed,
            thread_executor: EventLoopThreadExecutor::new(
                thread_id,
                ptr::null_mut(),
                super::event_loop::closed_exec_queue(),
            ),
        }
    }
}

struct ExclusiveRestoreGuard(Option<Arc<Mutex<WindowState>>>);
impl ExclusiveRestoreGuard {
    fn restore_now(&mut self) {
        if let Some(s) = self.0.take() {
            let is_excl = matches!(s.lock().unwrap_or_else(|e| e.into_inner()).fullscreen, Some(Fullscreen::Exclusive(_)));
            if is_excl { restore_exclusive_display_mode(); }
        }
    }
}
impl Drop for ExclusiveRestoreGuard {
    fn drop(&mut self) { self.restore_now(); }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        let window = self.window;
        let mut guard = ExclusiveRestoreGuard(Some(Arc::clone(&self.window_state)));
        // Serialize exclusive display-mode restore on UI thread AFTER queued `set_fullscreen`
        // transitions and before `DESTROY_MSG_ID`; guard restores on drop if loop exited.
        self.thread_executor.execute_in_thread(move || {
            guard.restore_now();
            // SAFETY: destroys the HWND on the UI thread that owns it.
            crate::win32::ignore(unsafe { PostMessageW(window.raw(), DESTROY_MSG_ID.get(), 0, 0) });
        });
    }
}

impl WindowBackend for Win32Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if self.destroyed.load(Ordering::Acquire) || !self.thread_executor.in_event_loop_thread() {
            return Err(HandleError::Unavailable);
        }
        let nz_hwnd = NonZeroIsize::new(self.hwnd() as isize).ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(nz_hwnd);
        // SAFETY: queries `GWLP_HINSTANCE` of our live `HWND`.
        handle.hinstance = NonZeroIsize::new(unsafe { get_window_long(self.hwnd(), GWLP_HINSTANCE) });
        // SAFETY: `self` keeps the Win32 `HWND` alive for the lifetime of the borrow.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `WindowsDisplayHandle` has no OS resource lifetime requirements.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }

    fn id(&self) -> WindowId { hwnd_to_window_id(self.hwnd()) }
    fn scale_factor(&self) -> f64 { self.atomics.scale_factor() }
    fn request_redraw(&self) {
        self.window_state_lock().redraw_requested = true;
        // SAFETY: marks `hwnd` for an internal `WM_PAINT`.
        crate::win32::ignore(unsafe { RedrawWindow(self.hwnd(), ptr::null(), ptr::null_mut(), RDW_INTERNALPAINT) });
    }
    fn reset_dead_keys(&self) {
        self.thread_executor.execute_in_thread(|| {
            // SAFETY: feeds an empty keyboard state for `VK_SPACE` on the UI thread to clear any
            // pending dead-key state.
            unsafe {
                let vk = u32::from(VK_SPACE);
                let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
                let kbd = [0u8; 256];
                let mut buf = [0u16; 8];
                let _ = ToUnicode(vk, sc, kbd.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, 0);
            }
        });
    }
    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        WindowArea::Inner.get_rect(self.hwnd()).map(|r| PhysicalPosition::new(r.left, r.top))
            .map_err(|_| NotSupportedError::with_reason("GetClientRect/ClientToScreen failed"))
    }
    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        WindowArea::Outer.get_rect(self.hwnd()).map(|r| PhysicalPosition::new(r.left, r.top))
            .map_err(|_| NotSupportedError::with_reason("GetWindowRect failed"))
    }
    fn set_outer_position(&self, position: Position) {
        let (window, state) = (self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || {
            let hwnd = window.raw();
            let pos = position.to_physical::<i32>(state.lock().unwrap_or_else(|e| e.into_inner()).scale_factor);
            WindowState::set_window_flags(state.lock().unwrap_or_else(|e| e.into_inner()), hwnd, |f| {
                f.set(WindowFlags::MAXIMIZED, false);
            });
            // SAFETY: moves `hwnd` on the UI thread outside any lock without resizing or activating.
            unsafe {
                crate::win32::ignore(SetWindowPos(
                    hwnd, ptr::null_mut(), pos.x, pos.y, 0, 0,
                    SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
                ));
                crate::win32::ignore(InvalidateRgn(hwnd, ptr::null_mut(), 0));
            }
        });
    }
    fn inner_size(&self) -> PhysicalSize<u32> { client_inner_size(self.hwnd()) }
    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        let (window, state) = (self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || {
            let hwnd = window.raw();
            let physical = size.to_physical::<u32>(state.lock().unwrap_or_else(|e| e.into_inner()).scale_factor);
            if physical != client_inner_size(hwnd) {
                WindowState::set_window_flags(state.lock().unwrap_or_else(|e| e.into_inner()), hwnd, |f| {
                    f.set(WindowFlags::MAXIMIZED, false);
                });
                // Copy post-update flags and release mutex BEFORE `set_size` (`SetWindowPos`).
                let flags = state.lock().unwrap_or_else(|e| e.into_inner()).window_flags;
                flags.set_size(hwnd, physical);
            }
        });
        None
    }
    fn outer_size(&self) -> PhysicalSize<u32> {
        WindowArea::Outer.get_rect(self.hwnd())
            .map(|r| PhysicalSize::new((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32))
            .unwrap_or_else(|_| PhysicalSize::new(0, 0))
    }
    fn set_min_inner_size(&self, min_size: Option<Size>) { self.window_state_lock().min_size = min_size; }
    fn set_max_inner_size(&self, max_size: Option<Size>) { self.window_state_lock().max_size = max_size; }
    fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        let state = self.window_state_lock();
        state.resize_increments.map(|s| s.to_physical(state.scale_factor))
    }
    fn set_resize_increments(&self, increments: Option<Size>) { self.window_state_lock().resize_increments = increments; }
    fn set_title(&self, title: &str) {
        let wide = encode_wide(title);
        // SAFETY: `wide` is NUL-terminated UTF-16.
        crate::win32::ignore(unsafe { SetWindowTextW(self.hwnd(), wide.as_ptr()) });
    }
    fn title(&self) -> String {
        // SAFETY: queries UTF-16 length and reads window title text.
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd());
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let read = GetWindowTextW(self.hwnd(), buf.as_mut_ptr(), buf.len() as i32);
            decode_wide(&buf[..read as usize]).to_string_lossy().into_owned()
        }
    }
    fn set_transparent(&self, transparent: bool) { self.update_flags(move |f| f.set(WindowFlags::TRANSPARENT, transparent)); }
    fn set_visible(&self, visible: bool) {
        let (window, state) = (self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || WindowState::apply_set_visible(&state, window.raw(), visible));
    }
    fn is_visible(&self) -> Option<bool> {
        // SAFETY: lock-free Win32 visibility query; stays accurate even after direct `ShowWindow`.
        Some(unsafe { IsWindowVisible(self.hwnd()) } != 0)
    }
    fn set_resizable(&self, resizable: bool) { self.update_flags(move |f| f.set(WindowFlags::RESIZABLE, resizable)); }
    fn is_resizable(&self) -> bool { self.window_state_lock().window_flags.contains(WindowFlags::RESIZABLE) }
    fn set_enabled_buttons(&self, buttons: WindowButtons) {
        self.update_flags(move |f| {
            f.set(WindowFlags::MINIMIZABLE, buttons.contains(WindowButtons::MINIMIZE));
            f.set(WindowFlags::MAXIMIZABLE, buttons.contains(WindowButtons::MAXIMIZE));
            f.set(WindowFlags::CLOSABLE, buttons.contains(WindowButtons::CLOSE));
        });
    }
    fn enabled_buttons(&self) -> WindowButtons {
        let flags = self.window_state_lock().window_flags;
        let mut b = WindowButtons::empty();
        b.set(WindowButtons::MINIMIZE, flags.contains(WindowFlags::MINIMIZABLE));
        b.set(WindowButtons::MAXIMIZE, flags.contains(WindowFlags::MAXIMIZABLE));
        b.set(WindowButtons::CLOSE, flags.contains(WindowFlags::CLOSABLE));
        b
    }
    fn set_minimized(&self, minimized: bool) {
        let (cur, window, state) = (is_minimized(self.hwnd()), self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || {
            state.lock().unwrap_or_else(|e| e.into_inner()).set_window_flags_in_place(|f| f.set(WindowFlags::MINIMIZED, cur));
            WindowState::set_window_flags(state.lock().unwrap_or_else(|e| e.into_inner()), window.raw(), |f| f.set(WindowFlags::MINIMIZED, minimized));
        });
    }
    fn is_minimized(&self) -> Option<bool> { Some(is_minimized(self.hwnd())) }
    fn set_maximized(&self, maximized: bool) { self.update_flags(move |f| f.set(WindowFlags::MAXIMIZED, maximized)); }
    fn is_maximized(&self) -> bool { is_maximized(self.hwnd()) }
    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        let window = self.window;
        let cur_mon = matches!(fullscreen, Some(Fullscreen::Borderless(None))).then(|| current_monitor(self.hwnd()));
        let state = Arc::clone(&self.window_state);
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.fullscreen == fullscreen { return; }
        if let (Some(Fullscreen::Borderless(Some(mon))), Some(cur)) = (&guard.fullscreen, cur_mon.as_ref()) {
            if mon == cur { return; }
        }
        let old = mem::replace(&mut guard.fullscreen, fullscreen.clone());
        drop(guard);
        self.thread_executor.execute_in_thread(move || {
            apply_fullscreen_transition(window.raw(), &state, old.clone(), fullscreen.clone());
        });
    }
    fn fullscreen(&self) -> Option<Fullscreen> { self.window_state_lock().fullscreen.clone() }
    fn set_decorations(&self, decorations: bool) {
        self.update_flags(move |f| f.set(WindowFlags::MARKER_DECORATIONS, decorations));
    }
    fn is_decorated(&self) -> bool { self.window_state_lock().window_flags.contains(WindowFlags::MARKER_DECORATIONS) }
    fn set_window_level(&self, level: WindowLevel) {
        self.update_flags(move |f| {
            f.set(WindowFlags::ALWAYS_ON_TOP, level == WindowLevel::AlwaysOnTop);
            f.set(WindowFlags::ALWAYS_ON_BOTTOM, level == WindowLevel::AlwaysOnBottom);
        });
    }
    fn set_window_icon(&self, window_icon: Option<Icon>) { self.apply_window_icon(window_icon, IconType::Small); }
    fn set_ime_cursor_area(&self, position: Position, size: Size) {
        let (window, state) = (self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || {
            let scale = state.lock().unwrap_or_else(|e| e.into_inner()).scale_factor;
            // SAFETY: updates IMM32 composition/candidate placement on the UI thread.
            unsafe { ImeContext::current(window.raw()).set_ime_cursor_area(position, size, scale) };
        });
    }
    fn set_ime_allowed(&self, allowed: bool) {
        let (window, state) = (self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || {
            // SAFETY: updates IMM32 context and state on the UI thread without holding `state`.
            unsafe { ImeContext::apply_set_ime_allowed(window.raw(), allowed, &state) };
        });
    }
    fn focus_window(&self) {
        // SAFETY: queries live Win32 visibility and foreground HWND.
        let (visible, fg) = unsafe { (IsWindowVisible(self.hwnd()) != 0, self.hwnd() == GetForegroundWindow()) };
        if visible && !is_minimized(self.hwnd()) && !fg {
            // SAFETY: activates `self.hwnd()` cleanly via `AllowSetForegroundWindow`.
            unsafe { force_window_active(self.hwnd()) };
        }
    }
    fn has_focus(&self) -> bool { self.atomics.focused() }
    fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        let window = self.window;
        // SAFETY: skips flashing when already active.
        if window.raw() == unsafe { GetActiveWindow() } {
            return;
        }
        self.thread_executor.execute_in_thread(move || {
            let (flags, count) = match request_type {
                Some(UserAttentionType::Critical) => (FLASHW_ALL | FLASHW_TIMERNOFG, u32::MAX),
                Some(UserAttentionType::Informational) => (FLASHW_TRAY | FLASHW_TIMERNOFG, 0),
                None => (FLASHW_STOP, 0),
            };
            let info = FLASHWINFO {
                cbSize: mem::size_of::<FLASHWINFO>() as u32, hwnd: window.raw(),
                dwFlags: flags, uCount: count, dwTimeout: 0,
            };
            // SAFETY: flashes taskbar button for `window`.
            crate::win32::ignore(unsafe { FlashWindowEx(&info) });
        });
    }
    fn set_theme(&self, theme: Option<Theme>) {
        let (window, state, destroyed) =
            (self.window, Arc::clone(&self.window_state), Arc::clone(&self.destroyed));
        self.thread_executor.execute_in_thread(move || {
            // Store `preferred_theme` BEFORE `try_theme`, outside `window_state_lock()`.
            state.lock().unwrap_or_else(|e| e.into_inner()).preferred_theme = theme;
            let current = try_theme(window.raw(), theme);
            state.lock().unwrap_or_else(|e| e.into_inner()).current_theme = current;
            if !destroyed.load(Ordering::Acquire) {
                reapply_window_cursor(window.raw(), &state);
            }
        });
    }
    fn theme(&self) -> Option<Theme> { Some(self.window_state_lock().current_theme) }
    fn set_content_protected(&self, protected: bool) {
        let aff = if protected { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        // SAFETY: sets capture exclusion affinity on `self.hwnd()`.
        crate::win32::ignore(unsafe { SetWindowDisplayAffinity(self.hwnd(), aff) });
    }
    fn set_cursor(&self, cursor: Cursor) {
        set_window_cursor(self.window, &self.window_state, &self.destroyed, &self.thread_executor, cursor);
    }
    fn set_cursor_position(&self, position: Position) -> Result<(), ExternalError> {
        let pos = position.to_physical::<i32>(self.scale_factor());
        let mut pt = POINT { x: pos.x, y: pos.y };
        // SAFETY: converts client coordinates to screen coordinates and warps cursor.
        if unsafe { ClientToScreen(self.hwnd(), &mut pt) } == 0 {
            return Err(ExternalError::Os(OsError::new(io::Error::last_os_error().to_string())));
        }
        // SAFETY: sets cursor position in virtual desktop coordinates.
        if unsafe { SetCursorPos(pt.x, pt.y) } != 0 { Ok(()) } else { Err(ExternalError::Os(OsError::new(io::Error::last_os_error().to_string()))) }
    }
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        if self.destroyed.load(Ordering::Acquire) { return Err(ExternalError::Ignored); }
        if self.thread_executor.in_event_loop_thread() {
            return apply_cursor_grab(&self.window_state, self.hwnd(), mode);
        }
        let (window, state, destroyed) =
            (self.window, Arc::clone(&self.window_state), Arc::clone(&self.destroyed));
        let (tx, rx) = mpsc::channel();
        let queued = self.thread_executor.execute_in_thread_checked(move || {
            let res = if destroyed.load(Ordering::Acquire) {
                Err(ExternalError::Ignored)
            } else {
                apply_cursor_grab(&state, window.raw(), mode)
            };
            crate::win32::ignore(tx.send(res));
        });
        if !queued { return Err(ExternalError::Ignored); }
        rx.recv().unwrap_or(Err(ExternalError::Ignored))
    }
    fn set_cursor_visible(&self, visible: bool) {
        set_window_cursor_visible(
            self.window,
            &self.window_state,
            &self.destroyed,
            &self.thread_executor,
            visible,
        );
    }
    fn drag_window(&self) -> Result<(), ExternalError> {
        self.start_os_drag(HTCAPTION as usize, true);
        Ok(())
    }
    fn drag_resize_window(&self, direction: ResizeDirection) -> Result<(), ExternalError> {
        let ht = match direction {
            ResizeDirection::East => HTRIGHT,
            ResizeDirection::North => HTTOP,
            ResizeDirection::NorthEast => HTTOPRIGHT,
            ResizeDirection::NorthWest => HTTOPLEFT,
            ResizeDirection::South => HTBOTTOM,
            ResizeDirection::SouthEast => HTBOTTOMRIGHT,
            ResizeDirection::SouthWest => HTBOTTOMLEFT,
            ResizeDirection::West => HTLEFT,
        };
        self.start_os_drag(ht as usize, false);
        Ok(())
    }
    fn show_window_menu(&self, position: Position) {
        let pos = position.to_physical::<i32>(self.scale_factor());
        let mut pt = POINT { x: pos.x, y: pos.y };
        // SAFETY: pops up the window's system menu at `pt` and posts any chosen `WM_SYSCOMMAND`.
        unsafe {
            crate::win32::ignore(ClientToScreen(self.hwnd(), &mut pt));
            let hmenu = GetSystemMenu(self.hwnd(), 0);
            if hmenu.is_null() {
                return;
            }
            let (max, enabled, resizable) = (self.is_maximized(), self.enabled_buttons(), self.is_resizable());
            let item = |ok: bool| MF_BYCOMMAND | if ok { MFS_ENABLED } else { MFS_DISABLED };
            crate::win32::ignore(EnableMenuItem(hmenu, SC_RESTORE, item(max)));
            crate::win32::ignore(EnableMenuItem(hmenu, SC_MOVE, item(!max)));
            crate::win32::ignore(EnableMenuItem(hmenu, SC_SIZE, item(!max && resizable)));
            crate::win32::ignore(EnableMenuItem(hmenu, SC_MINIMIZE, item(enabled.contains(WindowButtons::MINIMIZE))));
            crate::win32::ignore(EnableMenuItem(hmenu, SC_MAXIMIZE, item(!max && enabled.contains(WindowButtons::MAXIMIZE))));
            crate::win32::ignore(SetMenuDefaultItem(hmenu, u32::MAX, 0));
            let cmd = TrackPopupMenu(hmenu, TPM_LEFTALIGN | TPM_RETURNCMD, pt.x, pt.y, 0, self.hwnd(), ptr::null());
            if cmd != 0 {
                crate::win32::ignore(PostMessageW(self.hwnd(), WM_SYSCOMMAND, cmd as usize, 0));
            }
        }
    }
    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> {
        self.update_flags(move |f| f.set(WindowFlags::IGNORE_CURSOR_EVENT, !hittest));
        Ok(())
    }
    fn current_monitor(&self) -> Option<MonitorHandle> { Some(current_monitor(self.hwnd())) }
    fn available_monitors(&self) -> Vec<MonitorHandle> { available_monitors() }
    fn primary_monitor(&self) -> Option<MonitorHandle> { Some(primary_monitor()) }
}

impl Win32Window {
    pub(crate) fn windows_set_enable(&self, enabled: bool) {
        // SAFETY: enables or disables user input on `self.hwnd()`.
        crate::win32::ignore(unsafe { EnableWindow(self.hwnd(), i32::from(enabled)) });
    }
    pub(crate) fn windows_set_taskbar_icon(&self, taskbar_icon: Option<Icon>) { self.apply_window_icon(taskbar_icon, IconType::Big); }
    pub(crate) fn windows_set_skip_taskbar(&self, skip: bool) {
        let (window, state) = (self.window, Arc::clone(&self.window_state));
        self.thread_executor.execute_in_thread(move || {
            state.lock().unwrap_or_else(|e| e.into_inner()).skip_taskbar = skip;
            // SAFETY: updates lazy STA COM `ITaskbarList` on the UI thread outside any lock.
            unsafe { set_skip_taskbar(window.raw(), skip) };
        });
    }
    pub(crate) fn windows_set_undecorated_shadow(&self, shadow: bool) { self.update_flags(move |f| f.set(WindowFlags::MARKER_UNDECORATED_SHADOW, shadow)); }
    pub(crate) fn windows_set_system_backdrop(&self, backdrop_type: BackdropType) { self.set_dwm_attr(DWMWA_SYSTEMBACKDROP_TYPE, &(backdrop_type as i32)); }
    pub(crate) fn windows_set_border_color(&self, color: Option<WinColor>) { self.set_dwm_attr(DWMWA_BORDER_COLOR, &color.unwrap_or(WinColor::NONE).0); }
    pub(crate) fn windows_set_title_background_color(&self, color: Option<WinColor>) { self.set_dwm_attr(DWMWA_CAPTION_COLOR, &color.unwrap_or(WinColor::NONE).0); }
    pub(crate) fn windows_set_title_text_color(&self, color: WinColor) { self.set_dwm_attr(DWMWA_TEXT_COLOR, &color.0); }
    pub(crate) fn windows_set_corner_preference(&self, preference: CornerPreference) { self.set_dwm_attr(DWMWA_WINDOW_CORNER_PREFERENCE, &(preference as i32)); }
}

/// Stack-allocated creation context threaded through `CreateWindowExW` into `WM_NCCREATE`/`WM_CREATE`.
pub(crate) struct InitData<'a> {
    pub(crate) event_loop: &'a Win32ActiveLoop,
    pub(crate) attributes: WindowAttributes,
    pub(crate) window_flags: WindowFlags,
    pub(crate) window: Option<Win32Window>,
}

impl InitData<'_> {
    pub(crate) unsafe fn on_nccreate(&mut self, window: HWND) -> Option<isize> {
        let runner = self.event_loop.runner_shared.clone();
        let res = runner.catch_unwind(|| {
            // SAFETY: queries touch digitizer capability and registers touch window if ready.
            if (unsafe { GetSystemMetrics(SM_DIGITIZER) } as u32 & NID_READY) != 0 {
                // SAFETY: registers `window` for touch input with palm rejection.
                crate::win32::ignore(unsafe { RegisterTouchWindow(window, TWF_WANTPALM) });
            }
            // SAFETY: `window` is a freshly created HWND on this UI thread.
            let scale_factor = dpi_to_scale_factor(unsafe { hwnd_dpi(window) });
            let current_theme = try_theme(window, self.attributes.preferred_theme);
            let ws = WindowState::new(
                &self.attributes,
                scale_factor,
                current_theme,
                self.attributes.preferred_theme,
            );
            let atomics = Arc::clone(&ws.atomics);
            let state = Arc::new(Mutex::new(ws));
            WindowState::set_window_flags(
                state.lock().unwrap_or_else(|e| e.into_inner()),
                window,
                |f| *f = self.window_flags,
            );
            enable_non_client_dpi_scaling(window);
            // SAFETY: starts new windows with IME disabled until explicitly allowed.
            unsafe { ImeContext::set_ime_allowed(window, false) };

            let destroyed = Arc::new(AtomicBool::new(false));
            let win = Win32Window {
                window: SendHwnd(window),
                window_state: Arc::clone(&state),
                atomics,
                destroyed: Arc::clone(&destroyed),
                thread_executor: self.event_loop.create_thread_executor(),
            };
            let userdata = WindowData {
                window_state: state,
                destroyed,
                event_loop_runner: self.event_loop.runner_shared.clone(),
                key_event_builder: KeyEventBuilder::default(),
                hooks: WindowHooks::default(),
                userdata_removed: Cell::new(false),
                recurse_depth: Cell::new(0),
            };
            (win, userdata)
        });
        res.map(|(win, userdata)| {
            self.window = Some(win);
            let raw = Box::into_raw(Box::new(userdata));
            if let Some(nn) = NonNull::new(raw) {
                register_live_window(window, nn);
            }
            raw.expose_provenance() as isize
        })
    }

    pub(crate) unsafe fn on_create(&mut self) {
        let win = self.window.as_mut().expect("Win32Window missing in WM_CREATE");
        if self.attributes.transparent && !self.attributes.windows.no_redirection_bitmap {
            // SAFETY: enables DWM transparent composition via an empty blur-behind region.
            unsafe {
                let region = CreateRectRgn(0, 0, -1, -1);
                let bb = DWM_BLURBEHIND {
                    dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION, fEnable: 1,
                    hRgnBlur: region, fTransitionOnMaximized: 0,
                };
                if let Err(err) = HResult(DwmEnableBlurBehindWindow(win.hwnd(), &bb)).ok() {
                    crate::diag_log!(warn, "DwmEnableBlurBehindWindow failed: {err}");
                }
                crate::win32::ignore(DeleteObject(region));
            }
        }
        if self.attributes.windows.skip_taskbar { win.windows_set_skip_taskbar(true); }
        if self.attributes.window_icon.is_some() { win.set_window_icon(self.attributes.window_icon.clone()); }
        if self.attributes.windows.taskbar_icon.is_some() { win.windows_set_taskbar_icon(self.attributes.windows.taskbar_icon.clone()); }
        if self.attributes.content_protected { win.set_content_protected(true); }
        win.set_cursor(self.attributes.cursor.clone());
        win.set_visible(self.attributes.visible);
        win.set_enabled_buttons(self.attributes.enabled_buttons);

        let size = self.attributes.inner_size.unwrap_or_else(|| PhysicalSize::new(800u32, 600).into());
        let max_s = self.attributes.max_inner_size.unwrap_or_else(|| PhysicalSize::new(f64::MAX, f64::MAX).into());
        let min_s = self.attributes.min_inner_size.unwrap_or_else(|| PhysicalSize::new(0u32, 0).into());
        let _ = win.request_inner_size(Size::clamp(size, min_s, max_s, win.scale_factor()));
        if let Some(position) = self.attributes.position { win.set_outer_position(position); }
        if self.attributes.windows.system_backdrop != BackdropType::Auto { win.windows_set_system_backdrop(self.attributes.windows.system_backdrop); }
        if let Some(color) = self.attributes.windows.border_color { win.windows_set_border_color(Some(color)); }
        if let Some(color) = self.attributes.windows.title_background_color { win.windows_set_title_background_color(Some(color)); }
        if self.attributes.windows.title_text_color != WinColor::SYSTEM_DEFAULT { win.windows_set_title_text_color(self.attributes.windows.title_text_color); }
        if self.attributes.windows.corner_preference != CornerPreference::Default { win.windows_set_corner_preference(self.attributes.windows.corner_preference); }
    }
}

pub(crate) unsafe fn register_window_class(class_name: &[u16]) {
    let wc = WNDCLASSEXW {
        cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(public_window_callback),
        hInstance: get_instance_handle(),
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `class_name` is NUL-terminated UTF-16; duplicate registrations are harmless.
    let _ = unsafe { RegisterClassExW(&wc) };
}

/// Brings `handle` to foreground via `AllowSetForegroundWindow` + `SetForegroundWindow`.
pub(crate) unsafe fn force_window_active(handle: HWND) {
    // SAFETY: permits current process to move foreground focus without synthetic Alt keys.
    if unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) } != 0 { crate::win32::ignore(unsafe { SetForegroundWindow(handle) }); }
}

fn client_inner_size(hwnd: HWND) -> PhysicalSize<u32> {
    let mut r = RECT::default();
    // SAFETY: queries client dimensions of `hwnd`.
    if unsafe { GetClientRect(hwnd, &mut r) } != 0 {
        PhysicalSize::new((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
    } else { PhysicalSize::new(0, 0) }
}
fn apply_cursor_grab(state: &Mutex<WindowState>, hwnd: HWND, mode: CursorGrabMode) -> Result<(), ExternalError> {
    MouseProperties::set_cursor_flags_unlocked(state, hwnd, |f| {
        f.set(CursorFlags::GRABBED, mode != CursorGrabMode::None);
        f.set(CursorFlags::LOCKED, mode == CursorGrabMode::Locked);
    }).map_err(|err| ExternalError::Os(OsError::new(err.to_string())))
}
/// Packs signed 16-bit screen `(x, y)` coordinates by value into a Win32 `LPARAM`.
#[inline] pub(crate) fn pack_points(points: POINTS) -> LPARAM {
    (u32::from(points.x as u16) | (u32::from(points.y as u16) << 16)) as isize
}
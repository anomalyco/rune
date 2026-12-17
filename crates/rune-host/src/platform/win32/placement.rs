//! Where a maximized or minimized window goes back to (`WindowPlacement::restore`), as Windows
//! keeps it, and atomic `SetWindowPos` frame moves/resizes honouring `ResizeAnchor`. Windows moves
//! the restored frame with the window: Win+Shift+Arrow takes a maximized window to another display
//! and its restored frame with it, which reading the window's frame while it is restored can never
//! see.

#![allow(unsafe_code)]

use rune_win32::Win32::Foundation::{HWND, POINT, RECT};
use rune_win32::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    MonitorFromWindow,
};
use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    IsIconic, IsZoomed, SIZE_RESTORED, SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WINDOWPLACEMENT, WM_SIZE, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
    WS_MAXIMIZE,
};

/// What one atomic Win32 `SetWindowPos` call will do for a window frame request.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Win32WindowPosPlan {
    pub x: i32,
    pub y: i32,
    pub cx: i32,
    pub cy: i32,
    pub flags: u32,
    pub moved: bool,
    pub resized: bool,
    /// Clamped logical content size when a resize was requested.
    pub content_size: Option<(f32, f32)>,
    /// Applied logical content frame `[x, y, w, h]` in top-down desktop points.
    pub content_frame: Option<[f32; 4]>,
}

/// Outer window dimensions `(cx, cy)` in physical pixels for a logical content `size` at `scale`
/// and non-client `borders`.
#[doc(hidden)] pub fn outer_size_for_content(size: (f32, f32), scale: f64, borders: RECT) -> (i32, i32) {
    let cw = (f64::from(size.0) * scale).round().max(1.0) as i32;
    let ch = (f64::from(size.1) * scale).round().max(1.0) as i32;
    ((cw + borders.left + borders.right).max(1), (ch + borders.top + borders.bottom).max(1))
}

/// Computes the exact outer rect and `SetWindowPos` flags for a Win32 frame request in physical
/// pixels so moving and resizing (such as bottom-anchored `fit_content_height`) happen atomically
/// in a single `SetWindowPos` call with zero intermediate jump.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn plan_window_pos(
    current: [i32; 4],
    outer: Option<(i32, i32)>,
    min_outer: (i32, i32),
    center: bool,
    visible: [i32; 4],
    anchor: crate::ResizeAnchor,
    aspect: Option<crate::window::frame::AspectConstraint>,
) -> Win32WindowPosPlan {
    plan_window_pos_with_origin(current, None, outer, min_outer, center, visible, anchor, aspect)
}

/// Like [`plan_window_pos`], accepting an optional explicit outer-frame `origin` in physical
/// desktop pixels (`Tx::set_window_frame`, `WindowHandle::set_frame`).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn plan_window_pos_with_origin(
    current: [i32; 4],
    origin: Option<(i32, i32)>,
    outer: Option<(i32, i32)>,
    min_outer: (i32, i32),
    center: bool,
    visible: [i32; 4],
    anchor: crate::ResizeAnchor,
    aspect: Option<crate::window::frame::AspectConstraint>,
) -> Win32WindowPosPlan {
    let current_f = current.map(|v| v as f32);
    let origin_f = origin.map(|(x, y)| (x as f32, y as f32));
    let outer_f = outer.map(|(w, h)| (w.max(1) as f32, h.max(1) as f32));
    let min_outer_f = (min_outer.0.max(0) as f32, min_outer.1.max(0) as f32);
    let visible_f = visible.map(|v| v as f32);
    let raw = crate::window::frame::target_with_origin(
        current_f, origin_f, outer_f, min_outer_f, center, visible_f, anchor, aspect,
    );
    let rect = if origin.is_some() && !center {
        crate::window::frame::snap_edges(raw, 1.0)
    } else {
        crate::window::frame::snap_anchored(raw, 1.0, anchor)
    };
    let x = rect[0].round() as i32;
    let y = rect[1].round() as i32;
    let cx = rect[2].round().max(1.0) as i32;
    let cy = rect[3].round().max(1.0) as i32;
    let moved = (x, y) != (current[0], current[1]);
    let resized = outer.is_some() && (cx, cy) != (current[2], current[3]);
    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    if !moved { flags |= SWP_NOMOVE; }
    if !resized { flags |= SWP_NOSIZE; }
    Win32WindowPosPlan { x, y, cx, cy, flags, moved, resized, content_size: None, content_frame: None }
}

/// Clears `WS_MAXIMIZE` from a `GWL_STYLE` bitmask without altering any other style bits.
#[doc(hidden)] pub const fn strip_maximize_style(style: isize) -> isize {
    style & !(WS_MAXIMIZE as isize)
}

/// Adds `SWP_FRAMECHANGED` to `flags` when `WS_MAXIMIZE` was cleared via `SetWindowLongPtrW`,
/// so the atomic `SetWindowPos` recalculates non-client metrics (`WM_NCCALCSIZE`) at the target
/// rect without calling `ShowWindow(SW_RESTORE)`.
#[doc(hidden)] pub const fn swp_flags_for_unmaximize(flags: u32, was_zoomed: bool) -> u32 {
    if was_zoomed {
        flags | SWP_FRAMECHANGED
    } else {
        flags
    }
}

/// Packs client `(width, height)` into a Win32 `WM_SIZE` `LPARAM` (`MAKELPARAM(w, h)`),
/// clamping negative values to 0 and oversized values to `u16::MAX`.
#[doc(hidden)] pub const fn pack_wm_size_lparam(width: i32, height: i32) -> isize {
    let w = if width < 0 {
        0
    } else if width > u16::MAX as i32 {
        u16::MAX as u32
    } else {
        width as u32
    };
    let h = if height < 0 {
        0
    } else if height > u16::MAX as i32 {
        u16::MAX as u32
    } else {
        height as u32
    };
    ((h << 16) | w) as isize
}

/// Clears `WS_MAXIMIZE` directly on `hwnd` via `SetWindowLongPtrW` instead of calling
/// `ShowWindow(hwnd, SW_RESTORE)`, which would both unhide a hidden window and activate it
/// (stealing foreground focus and flashing `rcNormalPosition`).
///
/// Returns `true` when `WS_MAXIMIZE` was set and cleared; callers must include
/// `SWP_FRAMECHANGED` in the subsequent `SetWindowPos` and call `notify_restored_size` if
/// `winit`'s cached `WindowFlags::MAXIMIZED` remains set afterwards.
#[doc(hidden)] pub unsafe fn clear_maximize_style(hwnd: HWND) -> bool {
    // SAFETY: caller guarantees `hwnd` is a live top-level window owned by this thread.
    unsafe {
        if IsZoomed(hwnd) == 0 {
            return false;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, strip_maximize_style(style));
        true
    }
}

/// Dispatches a synchronous `WM_SIZE(SIZE_RESTORED)` with `hwnd`'s current client dimensions
/// so `winit`'s window procedure clears its cached `WindowFlags::MAXIMIZED` in place without
/// calling `ShowWindow(SW_RESTORE)` when a move-only or same-size unmaximize did not emit
/// `WM_SIZE` on its own.
#[doc(hidden)] pub unsafe fn notify_restored_size(hwnd: HWND) {
    // SAFETY: caller guarantees `hwnd` is a live top-level window owned by this thread.
    unsafe {
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetClientRect(hwnd, &mut client) != 0 {
            let lparam = pack_wm_size_lparam(client.right - client.left, client.bottom - client.top);
            SendMessageW(hwnd, WM_SIZE, SIZE_RESTORED as usize, lparam);
        }
    }
}

/// Resizes `hwnd` in place (`SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER`)
/// to the outer dimensions returned by `outer_for_hwnd`, clearing `WS_MAXIMIZE` directly via
/// `SetWindowLongPtrW` + `SWP_FRAMECHANGED` instead of `ShowWindow(SW_RESTORE)`.
///
/// `outer_for_hwnd` runs after `WS_MAXIMIZE` is cleared so border metrics reflect the restored
/// style. Returns `true` when `WS_MAXIMIZE` was cleared.
#[doc(hidden)] pub unsafe fn resize_hwnd_no_activate(
    hwnd: HWND,
    outer_for_hwnd: impl FnOnce(HWND) -> (i32, i32),
) -> bool {
    // SAFETY: caller guarantees `hwnd` is a live top-level window owned by this thread.
    unsafe {
        let was_zoomed = clear_maximize_style(hwnd);
        let (cx, cy) = outer_for_hwnd(hwnd);
        let flags = swp_flags_for_unmaximize(
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            was_zoomed,
        );
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, cx.max(1), cy.max(1), flags);
        was_zoomed
    }
}

/// `HWND`-level core of [`apply_window_frame`]; returns the applied plan and whether
/// `WS_MAXIMIZE` was cleared.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub unsafe fn apply_hwnd_frame(
    hwnd: HWND,
    scale: f64,
    has_decorations: bool,
    origin: Option<(f32, f32)>,
    size: Option<(f32, f32)>,
    min_size: (f32, f32),
    center: bool,
    anchor: crate::ResizeAnchor,
    aspect_ratio: Option<(f32, f32)>,
) -> Option<(Win32WindowPosPlan, bool)> {
    // SAFETY: caller guarantees `hwnd` is a live top-level window owned by this thread.
    unsafe {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        let was_zoomed = (size.is_some() || origin.is_some()) && clear_maximize_style(hwnd);
        let current = [r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1)];
        let dpi = match GetDpiForWindow(hwnd) {
            0 => (scale * 96.0).round().max(96.0) as u32,
            d => d,
        };
        let borders = super::frame::restored_borders(hwnd, dpi, has_decorations);
        let outer = size.map(|size| outer_size_for_content(size, scale, borders));
        let min_outer = outer_size_for_content(min_size, scale, borders);
        let outer_origin = if center {
            None
        } else {
            origin.map(|(ox, oy)| (
                (f64::from(ox) * scale).round() as i32 - borders.left,
                (f64::from(oy) * scale).round() as i32 - borders.top,
            ))
        };
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        let monitor = if let Some((ox, oy)) = outer_origin {
            let (ow, oh) = outer.unwrap_or((current[2], current[3]));
            let target_rect = RECT { left: ox, top: oy, right: ox + ow, bottom: oy + oh };
            MonitorFromRect(&target_rect, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
        };
        let visible = if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
            let w = info.rcWork;
            [w.left, w.top, (w.right - w.left).max(1), (w.bottom - w.top).max(1)]
        } else {
            current
        };
        let chrome = ((borders.left + borders.right).max(0) as f32, (borders.top + borders.bottom).max(0) as f32);
        let aspect = aspect_ratio.map(|ratio| crate::window::frame::AspectConstraint { ratio, chrome });
        let mut plan = plan_window_pos_with_origin(current, outer_origin, outer, min_outer, center, visible, anchor, aspect);
        plan.flags = swp_flags_for_unmaximize(plan.flags, was_zoomed);
        let cw = ((plan.cx - borders.left - borders.right).max(1) as f32 / scale as f32).max(min_size.0);
        let ch = ((plan.cy - borders.top - borders.bottom).max(1) as f32 / scale as f32).max(min_size.1);
        let cx_pt = (plan.x + borders.left) as f32 / scale as f32;
        let cy_pt = (plan.y + borders.top) as f32 / scale as f32;
        if size.is_some() {
            plan.content_size = Some((cw, ch));
        }
        plan.content_frame = Some([cx_pt, cy_pt, cw, ch]);
        if plan.moved || plan.resized || was_zoomed {
            SetWindowPos(hwnd, std::ptr::null_mut(), plan.x, plan.y, plan.cx, plan.cy, plan.flags);
        }
        plan.resized |= was_zoomed;
        Some((plan, was_zoomed))
    }
}

/// Atomically applies a window origin, size, and/or centring request on Windows in one
/// `SetWindowPos`, honouring `anchor` (when no explicit `origin` is supplied) and clamping both
/// size and position against the target monitor's work area (`rcWork`), without shrinking below
/// `min_size`, so combined move+resize calls never tear between separate Win32 calls.
#[doc(hidden)] pub fn apply_window_frame(
    window: &winit::window::Window,
    origin: Option<(f32, f32)>,
    size: Option<(f32, f32)>,
    min_size: (f32, f32),
    center: bool,
    anchor: crate::ResizeAnchor,
    aspect_ratio: Option<(f32, f32)>,
) -> Option<Win32WindowPosPlan> {
    let hwnd = super::hwnd(window)?;
    let scale = crate::window::handle::sanitize_scale(window.scale_factor());
    // SAFETY: Win32 queries and `SetWindowPos` on a live window owned by this thread.
    unsafe {
        let (plan, was_zoomed) = apply_hwnd_frame(
            hwnd, scale, window.is_decorated(), origin, size, min_size, center, anchor, aspect_ratio,
        )?;
        if was_zoomed && window.is_maximized() {
            notify_restored_size(hwnd);
        }
        Some(plan)
    }
}

/// `HWND`-level core of [`restore_frame`].
#[doc(hidden)] pub unsafe fn restore_hwnd_frame(
    hwnd: HWND,
    has_decorations: bool,
) -> Option<((i32, i32), (u32, u32))> {
    // SAFETY: caller guarantees `hwnd` is a live top-level window owned by this thread; each
    // struct carries its size.
    unsafe {
        let mut p: WINDOWPLACEMENT = std::mem::zeroed();
        p.length = size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(hwnd, &mut p) == 0 { return None; }
        let mut r = p.rcNormalPosition;
        // Workspace coordinates, whose origin is the top-left of the work area of the display
        // the frame is on (a taskbar on the left or top moves it); a tool window's are the
        // screen's. Chromium converts them the same way (`HWNDMessageHandler::GetWindowPlacement`).
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0 {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
                let (dx, dy) = (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top);
                (r.left, r.top, r.right, r.bottom) = (r.left + dx, r.top + dy, r.right + dx, r.bottom + dy);
            }
        }
        let b = super::frame::restored_borders(hwnd, GetDpiForWindow(hwnd), has_decorations);
        let width = (r.right - r.left - b.left - b.right).max(1) as u32;
        let height = (r.bottom - r.top - b.top - b.bottom).max(1) as u32;
        Some(((r.left, r.top), (width, height)))
    }
}

/// The frame restoring `window` returns to: its top-left in desktop pixels and its content
/// size, the space `WindowOptions::position` and `physical_size` take.
#[doc(hidden)] pub fn restore_frame(window: &winit::window::Window) -> Option<((i32, i32), (u32, u32))> {
    let hwnd = super::hwnd(window)?;
    // SAFETY: plain queries on a live window this thread owns; each struct carries its size.
    unsafe { restore_hwnd_frame(hwnd, window.is_decorated()) }
}

/// Outer top-left, client top-left in screen coordinates, and client pixel size for `hwnd`,
/// returning `None` instead of panicking when `hwnd` is null or has already been destroyed
/// (`IsWindow`, `GetWindowRect`, `ClientToScreen`, or `GetClientRect` returns `0`).
#[doc(hidden)] pub fn hwnd_placement_rects(hwnd: HWND) -> Option<((i32, i32), (i32, i32), (u32, u32))> {
    if !super::is_live_hwnd(hwnd) {
        return None;
    }
    let mut outer = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut inner = POINT { x: 0, y: 0 };
    let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `hwnd` passed `IsWindow`; each Win32 query writes only to its local stack
    // out-parameter and returns `0` if the handle is no longer valid.
    unsafe {
        if GetWindowRect(hwnd, &mut outer) == 0
            || ClientToScreen(hwnd, &mut inner) == 0
            || GetClientRect(hwnd, &mut client) == 0
        {
            return None;
        }
    }
    let width = (client.right - client.left).max(0) as u32;
    let height = (client.bottom - client.top).max(0) as u32;
    Some(((outer.left, outer.top), (inner.x, inner.y), (width, height)))
}

/// Fallible Win32 wrapper for `sample_native_placement`; avoids `winit`'s panicking
/// `GetWindowRect` / `ClientToScreen` / `GetClientRect` assertions after window destruction.
#[doc(hidden)] pub fn window_placement_rects(
    window: &winit::window::Window,
) -> Option<((i32, i32), (i32, i32), (u32, u32))> {
    super::hwnd(window).and_then(hwnd_placement_rects)
}

/// The window's current outer frame size in logical points (`GetWindowRect / scale_factor`),
/// matching the outer-frame coordinate space of `WindowHandle::placement` and `set_outer_frame`.
#[doc(hidden)] pub fn outer_size(window: &winit::window::Window) -> Option<(f32, f32)> {
    let hwnd = super::hwnd(window)?;
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `GetWindowRect` is a read-only Win32 query on a live top-level window.
    if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
        return None;
    }
    let width = (r.right - r.left).max(0) as u32;
    let height = (r.bottom - r.top).max(0) as u32;
    Some(crate::window::handle::physical_outer_size_to_logical((width, height), window.scale_factor()))
}

/// Plans an atomic Win32 `SetWindowPos` for an explicit logical outer-frame `position` and `size`
/// converted to physical desktop pixels at `scale`.
#[doc(hidden)] pub fn plan_outer_frame(
    current: [i32; 4],
    position: (f64, f64),
    size: (f32, f32),
    scale: f64,
) -> Win32WindowPosPlan {
    let scale = crate::window::handle::sanitize_scale(scale);
    let x = (position.0 * scale).round() as i32;
    let y = (position.1 * scale).round() as i32;
    let cx = (f64::from(size.0) * scale).round().max(1.0) as i32;
    let cy = (f64::from(size.1) * scale).round().max(1.0) as i32;
    let moved = (x, y) != (current[0], current[1]);
    let resized = (cx, cy) != (current[2], current[3]);
    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    if !moved {
        flags |= SWP_NOMOVE;
    }
    if !resized {
        flags |= SWP_NOSIZE;
    }
    Win32WindowPosPlan { x, y, cx, cy, flags, moved, resized, content_size: None, content_frame: None }
}

/// `HWND`-level core of [`set_outer_frame`]; returns the applied plan and whether
/// `WS_MAXIMIZE` was cleared.
#[doc(hidden)] pub unsafe fn set_hwnd_outer_frame(
    hwnd: HWND,
    position: (f64, f64),
    size: (f32, f32),
    scale: f64,
) -> Option<(Win32WindowPosPlan, bool)> {
    // SAFETY: caller guarantees `hwnd` is a live top-level window owned by this thread.
    unsafe {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        let was_zoomed = clear_maximize_style(hwnd);
        let current = [r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1)];
        let mut plan = plan_outer_frame(current, position, size, scale);
        plan.flags = swp_flags_for_unmaximize(plan.flags, was_zoomed);
        if plan.moved || plan.resized || was_zoomed {
            SetWindowPos(hwnd, std::ptr::null_mut(), plan.x, plan.y, plan.cx, plan.cy, plan.flags);
        }
        plan.resized |= was_zoomed;
        Some((plan, was_zoomed))
    }
}

/// Atomically moves and resizes `window`'s outer frame to logical `position` and `size` in a
/// single `SetWindowPos` call, clearing `WS_MAXIMIZE` directly if maximized without calling
/// `ShowWindow(SW_RESTORE)` so hidden windows stay hidden and unfocused windows never steal
/// foreground focus or flash `rcNormalPosition`.
#[doc(hidden)] pub fn set_outer_frame(
    window: &winit::window::Window,
    position: (f64, f64),
    size: (f32, f32),
) -> Option<Win32WindowPosPlan> {
    let hwnd = super::hwnd(window)?;
    let scale = crate::window::handle::sanitize_scale(window.scale_factor());
    // SAFETY: Win32 queries and `SetWindowPos` on a live window owned by this thread.
    unsafe {
        let (mut plan, was_zoomed) = set_hwnd_outer_frame(hwnd, position, size, scale)?;
        if was_zoomed && window.is_maximized() {
            notify_restored_size(hwnd);
        }
        let new_scale = crate::window::handle::sanitize_scale(window.scale_factor());
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetClientRect(hwnd, &mut client) != 0 {
            let width = (client.right - client.left).max(0) as u32;
            let height = (client.bottom - client.top).max(0) as u32;
            if width > 0 && height > 0 {
                plan.content_size = Some((
                    (f64::from(width) / new_scale) as f32,
                    (f64::from(height) / new_scale) as f32,
                ));
            }
        }
        Some(plan)
    }
}

/// Single `ShowWindow` command for restoring a minimized Win32 window without losing
/// `WPF_RESTORETOMAXIMIZED` placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Win32RestoreAction {
    /// Window is not iconic and already in its expected normal or maximized state.
    None,
    /// Window is iconic (`IsIconic != 0`): issue one `ShowWindow(hwnd, SW_RESTORE)` so Windows
    /// honours `WPF_RESTORETOMAXIMIZED` for maximized windows and restores normal windows to
    /// `rcNormalPosition`.
    Restore,
    /// Window was minimized from maximized before a hidden `OrderIn` (`set_visible(true)` ->
    /// `SW_SHOWNOACTIVATE`) unminimized it to normal bounds; issue `ShowWindow(hwnd, SW_MAXIMIZE)`
    /// while the window is still DWM-cloaked so maximized placement is preserved.
    Maximize,
}

/// Whether Win32 `WINDOWPLACEMENT.flags` on an iconic window records `WPF_RESTORETOMAXIMIZED`.
#[doc(hidden)] pub const fn placement_restores_to_maximized(is_iconic: bool, placement_flags: u32) -> bool {
    is_iconic && (placement_flags & WPF_RESTORETOMAXIMIZED) != 0
}

/// Decides which single `ShowWindow` command restores a Win32 window without `winit`'s
/// multi-`ShowWindow` `set_minimized(false)` sequence stripping maximized placement.
#[doc(hidden)] pub const fn plan_win32_restore(
    is_iconic: bool,
    is_zoomed: bool,
    was_minimized_from_maximized: bool,
) -> Win32RestoreAction {
    if is_iconic {
        Win32RestoreAction::Restore
    } else if was_minimized_from_maximized && !is_zoomed {
        Win32RestoreAction::Maximize
    } else {
        Win32RestoreAction::None
    }
}

/// Whether `window` is currently minimized (`IsIconic`) with `WPF_RESTORETOMAXIMIZED` set in its
/// Win32 `WINDOWPLACEMENT`, meaning restoring it should return it maximized.
#[doc(hidden)] pub fn is_minimized_from_maximized(window: &winit::window::Window) -> bool {
    let Some(hwnd) = super::hwnd(window) else { return false };
    // SAFETY: Read-only Win32 queries on a live top-level window owned by this thread;
    // `WINDOWPLACEMENT::length` is initialized before calling `GetWindowPlacement`.
    unsafe {
        if IsIconic(hwnd) == 0 {
            return false;
        }
        let mut p: WINDOWPLACEMENT = std::mem::zeroed();
        p.length = size_of::<WINDOWPLACEMENT>() as u32;
        GetWindowPlacement(hwnd, &mut p) != 0 && placement_restores_to_maximized(true, p.flags)
    }
}

/// Unminimizes `window` on Windows via a single `ShowWindow(hwnd, SW_RESTORE)` so Windows
/// respects `WPF_RESTORETOMAXIMIZED` (returning a window minimized from maximized back to
/// maximized) and restores normal windows to `rcNormalPosition`.
///
/// Avoids calling `winit::window::Window::set_minimized(false)` while iconic because Rune creates
/// Windows windows with `active(false)` and `winit`'s `WindowFlags::apply_diff` mutates
/// `MARKER_ACTIVATE` only on a by-value copy, causing `ShowWindow(SW_SHOWNOACTIVATE)` (or
/// `ShowWindow(SW_MAXIMIZE)`) to run before `ShowWindow(SW_RESTORE)` and strip maximized state.
/// Windows updates `winit`'s `WindowFlags::MAXIMIZED` synchronously via `WM_SIZE`; once
/// `IsIconic(hwnd) == 0`, calling `set_minimized(false)` clears `winit`'s cached
/// `WindowFlags::MINIMIZED` in place with an empty diff (zero extra `ShowWindow` calls).
#[doc(hidden)] pub fn restore_minimized(window: &winit::window::Window, was_minimized_from_maximized: bool) {
    let Some(hwnd) = super::hwnd(window) else { return };
    // SAFETY: `IsIconic`, `IsZoomed`, and `ShowWindow` target a live top-level window owned by
    // the event-loop thread.
    let still_iconic = unsafe {
        match plan_win32_restore(
            IsIconic(hwnd) != 0,
            IsZoomed(hwnd) != 0,
            was_minimized_from_maximized,
        ) {
            Win32RestoreAction::None => {}
            Win32RestoreAction::Restore => {
                ShowWindow(hwnd, SW_RESTORE);
            }
            Win32RestoreAction::Maximize => {
                ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
        IsIconic(hwnd) != 0
    };
    if !still_iconic {
        window.set_minimized(false);
    }
}

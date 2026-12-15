//! Win32 hook traits, sound `Win32Next` forwarder, pointer telemetry types, and aspect-ratio math.

use super::HWND;

/// Unsigned low 16-bit word extractor for Win32 `WPARAM` / `LPARAM`.
#[inline]
pub const fn loword_u16(x: isize) -> u16 {
    (x as u32 & 0xffff) as u16
}

/// Unsigned high 16-bit word extractor for Win32 `WPARAM` / `LPARAM`.
#[inline]
pub const fn hiword_u16(x: isize) -> u16 {
    ((x as u32 >> 16) & 0xffff) as u16
}

/// Signed low 16-bit coordinate extractor for Win32 `LPARAM` (safe for negative multi-monitor coordinates).
#[inline]
pub const fn loword_i16(x: isize) -> i16 {
    loword_u16(x) as i16
}

/// Signed high 16-bit coordinate extractor for Win32 `LPARAM` (safe for negative multi-monitor coordinates).
#[inline]
pub const fn hiword_i16(x: isize) -> i16 {
    hiword_u16(x) as i16
}

/// Raw `POINTER_PEN_INFO` telemetry captured during `WM_POINTER*` (`PT_PEN`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win32PenInfo {
    pub pointer_id: u32,
    pub pen_flags: u32,
    pub pen_mask: u32,
    pub pressure: u32,
    pub rotation: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
}

/// Raw `POINTER_TOUCH_INFO` telemetry captured during `WM_POINTER*` (`PT_TOUCH`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win32TouchInfo {
    pub pointer_id: u32,
    pub touch_mask: u32,
    pub contact_width_px: i32,
    pub contact_height_px: i32,
    pub pressure: u32,
}

/// Pointer source and raw telemetry of the `WM_TOUCH` / `WM_POINTER*` message currently dispatching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Win32PointerSample {
    Touch(Option<Win32TouchInfo>),
    Pen(Option<Win32PenInfo>),
    Mouse,
    Touchpad,
}

/// Result of a pre-filter Win32 message hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Win32HookOutcome {
    /// Hook did not consume the message; continue down `RuneWndProc`.
    Pass,
    /// Hook consumed the message and returns this `LRESULT`.
    Handled(isize),
}

/// Win32 WTS session-change registration callbacks (`WM_WTSSESSION_CHANGE` + `WM_NCDESTROY` cleanup).
#[derive(Clone, Copy)]
pub struct Win32WtsSessionHook {
    pub on_session_change: fn(hwnd: HWND, wparam: usize),
    pub unregister: fn(hwnd: HWND),
}

/// Process-wide system settings callback (`WM_SETTINGCHANGE`, `WM_SYSCOLORCHANGE`, `WM_THEMECHANGED`).
pub type SystemSettingsHook = fn(
    hwnd: HWND,
    msg: u32,
    wparam: usize,
    area_utf16: Option<&[u16]>,
    run_theme_check: &mut dyn FnMut(),
);

/// Per-window native menu bar & modal menu-loop hook (`WM_COMMAND`, `WM_ENTERMENULOOP`, `WM_EXITMENULOOP`).
pub trait Win32MenuHook {
    fn on_menu_command(&self, hwnd: HWND, cmd_id: u16) -> bool {
        let _ = (hwnd, cmd_id);
        false
    }
    fn on_enter_menu_loop(&self, hwnd: HWND, is_track_popup_menu: bool);
    fn on_exit_menu_loop(&self, hwnd: HWND);
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Per-window parent observer for non-activating Win32 `PopupHost` popups (supports multiple concurrent tokens).
pub trait Win32PopupParentHook {
    fn on_parent_message(&self, hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Win32HookOutcome;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Per-window parent observer for hosted `NativeView` child `HWND`s (`WM_KILLFOCUS` suppression & `WM_DESTROY` detach).
pub trait Win32NativeViewHook {
    fn on_parent_message(&self, hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Win32HookOutcome;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Per-window UI Automation & focus observer (`WM_GETOBJECT`, `WM_SETFOCUS`, `WM_KILLFOCUS`, `WM_ACTIVATE*`, `WM_THEMECHANGED`).
pub trait Win32A11yHook {
    fn on_message(&self, hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Win32HookOutcome;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Per-window `IDirectManipulation` Precision Touchpad hook (`DM_POINTERHITTEST` & `WM_NCDESTROY` COM teardown).
pub trait Win32DirectManipulationHook {
    fn on_pointer_hittest(&self, hwnd: HWND, wparam: usize, lparam: isize) -> Win32HookOutcome;
    fn on_ncdestroy(&self, hwnd: HWND);
}

/// Per-window IMM32/TSF reconversion, clause, unfocused-suppression, and `WM_INPUTLANGCHANGE` hook.
pub trait Win32ImeHook {
    fn on_ime_message(&self, hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Win32HookOutcome;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Sound forwarder passed to `around_message` hooks so safe Rust can only chain the original
/// OS-delivered Win32 message (never forging arbitrary `WPARAM`/`LPARAM` pointers).
pub struct Win32Next<'a> {
    run: &'a mut dyn FnMut(bool) -> isize,
}

impl<'a> Win32Next<'a> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    pub(crate) fn new(run: &'a mut dyn FnMut(bool) -> isize) -> Self {
        Self { run }
    }

    /// Forwards the original OS-delivered `(hwnd, msg, wparam, lparam)` unchanged.
    #[inline]
    pub fn call(&mut self) -> isize {
        (self.run)(false)
    }

    /// Forwards `WM_NCACTIVATE` with `lparam = -1` (the documented Win32 sentinel suppressing
    /// classic non-client painting while keeping the original `wparam`). For other messages,
    /// behaves identically to [`Self::call`].
    #[inline]
    pub fn call_suppress_nc_paint(&mut self) -> isize {
        (self.run)(true)
    }
}

/// Per-window `OverlayWindow` hit-test, click observation, and DWM `WS_ACTIVECAPTION` backdrop hook.
pub trait Win32OverlayHook {
    fn around_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
        next: &mut Win32Next<'_>,
    ) -> isize;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Per-window custom chrome (`CustomFrame`) or borderless drag-region (`DragRegions`) hook.
pub trait Win32ChromeHook {
    fn around_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
        next: &mut Win32Next<'_>,
    ) -> isize;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Per-window modal size-move loop (`ModalTickState`), `ResizeSync` (`WVR_VALIDRECTS` / `WM_PAINT`), and cross-DPI drag hook.
pub trait Win32ResizeModalHook {
    fn around_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
        next: &mut Win32Next<'_>,
    ) -> isize;
    fn on_ncdestroy(&self, hwnd: HWND) {
        let _ = hwnd;
    }
}

/// Projects a proposed Win32 `WM_SIZING` outer rect `[left, top, right, bottom]` onto content
/// aspect `ratio`, keeping the opposite edge/corner anchored and respecting `[min_content, max_content]`.
#[doc(hidden)]
pub fn adjust_win32_aspect_sizing_rect(
    rect: [i32; 4],
    wmsz: u32,
    chrome: (i32, i32),
    ratio: (f32, f32),
    min_content: Option<(i32, i32)>,
    max_content: Option<(i32, i32)>,
) -> [i32; 4] {
    if !ratio.0.is_finite() || !ratio.1.is_finite() || ratio.0 <= 0.0 || ratio.1 <= 0.0 {
        return rect;
    }
    let r = f64::from(ratio.0) / f64::from(ratio.1);
    if !r.is_finite() || r <= 0.0 {
        return rect;
    }
    let chrome_w = chrome.0.max(0);
    let chrome_h = chrome.1.max(0);
    let prop_w = (i64::from(rect[2]) - i64::from(rect[0]) - i64::from(chrome_w)).max(1) as f64;
    let prop_h = (i64::from(rect[3]) - i64::from(rect[1]) - i64::from(chrome_h)).max(1) as f64;
    let (min_w, min_h) = min_content.map_or((1, 1), |(w, h)| (w.max(1), h.max(1)));
    let max_box = max_content.map(|(w, h)| (w.max(min_w), h.max(min_h)));
    let w_lo = f64::from(min_w).max(f64::from(min_h) * r).max(1.0).max(r);
    let w_hi = max_box.map_or(f64::INFINITY, |(mx_w, mx_h)| f64::from(mx_w).min(f64::from(mx_h) * r));
    let (raw_w, raw_h) = match wmsz {
        1 | 2 => (prop_w, prop_w / r),
        3 | 6 => (prop_h * r, prop_h),
        4 | 5 | 7 | 8 => {
            let h = (prop_w * r + prop_h) / (r * r + 1.0);
            (h * r, h)
        }
        _ => return rect,
    };
    let (mut cw, mut ch) = if w_lo <= w_hi {
        let clamped_w = raw_w.clamp(w_lo, w_hi);
        (clamped_w.round().max(1.0) as i32, (clamped_w / r).round().max(1.0) as i32)
    } else {
        (raw_w.round().max(1.0) as i32, raw_h.round().max(1.0) as i32)
    };
    cw = cw.max(min_w);
    ch = ch.max(min_h);
    if let Some((mx_w, mx_h)) = max_box {
        cw = cw.min(mx_w);
        ch = ch.min(mx_h);
    }
    let ow = cw.saturating_add(chrome_w);
    let oh = ch.saturating_add(chrome_h);
    match wmsz {
        1 => [rect[2].saturating_sub(ow), rect[1], rect[2], rect[1].saturating_add(oh)],
        2 => [rect[0], rect[1], rect[0].saturating_add(ow), rect[1].saturating_add(oh)],
        3 => [rect[0], rect[3].saturating_sub(oh), rect[0].saturating_add(ow), rect[3]],
        6 => [rect[0], rect[1], rect[0].saturating_add(ow), rect[1].saturating_add(oh)],
        4 => [rect[2].saturating_sub(ow), rect[3].saturating_sub(oh), rect[2], rect[3]],
        5 => [rect[0], rect[3].saturating_sub(oh), rect[0].saturating_add(ow), rect[3]],
        7 => [rect[2].saturating_sub(ow), rect[1], rect[2], rect[1].saturating_add(oh)],
        8 => [rect[0], rect[1], rect[0].saturating_add(ow), rect[1].saturating_add(oh)],
        _ => rect,
    }
}


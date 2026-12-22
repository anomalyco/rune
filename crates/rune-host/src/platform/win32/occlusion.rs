//! Whether a window can be seen, asked when it's about to draw a frame (`window::look`), never
//! listened for. Nothing in the process hears other apps' windows: a window that draws nothing
//! costs nothing whatever the rest of the desktop does, and one that draws pays one walk of the
//! z-order a quarter second at most.
//!
//! The walk is Chromium's `WindowOcclusionCalculator`'s: from the top of the z-order down, what's
//! left of the screens shrinks by each opaque window, and the window shows if any of what's left
//! is in its rect when the walk reaches it. Minimised, on another virtual desktop (DWM cloaks it)
//! or behind the lock screen, it's covered too.
//!
//! Only on the desktop the user sees. A window on another one (a capture harness's hidden
//! desktop, which several apps share) is never covered, so it keeps drawing for whoever reads
//! its pixels.

#![allow(unsafe_code)]

use std::cell::Cell;

use rune_win32::Win32::Foundation::{HWND, LPARAM, RECT, TRUE};
use rune_win32::core::BOOL;
use rune_win32::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use rune_win32::Win32::Graphics::Gdi::{
    COMPLEXREGION, CombineRgn, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, GetWindowRgn, HDC, HMONITOR, HRGN,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, RGN_DIFF, RGN_OR, RectInRegion,
};
use rune_win32::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_READOBJECTS, GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, UOI_NAME};
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetLayeredWindowAttributes, GetWindowLongW, GetWindowPlacement, IsIconic, IsWindow, IsWindowVisible,
    LWA_ALPHA, LWA_COLORKEY, SW_MAXIMIZE, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WM_ACTIVATE, WM_ACTIVATEAPP, WM_SHOWWINDOW, WM_SIZE, WM_WINDOWPOSCHANGED,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

/// `DWM_CLOAKED_APP` (not exported by `rune-win32`).
const DWM_CLOAKED_APP: u32 = 0x1;
/// `WM_DWMCOLORIZATIONCOLORCHANGED` (not exported by `rune-win32`).
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
/// `EVENT_OBJECT_CLOAKED` (not exported by `rune-win32`).
const EVENT_OBJECT_CLOAKED: u32 = 0x8017;
/// `EVENT_OBJECT_UNCLOAKED` (not exported by `rune-win32`).
const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;
/// `OBJID_WINDOW` (not exported by `rune-win32`).
const OBJID_WINDOW: i32 = 0;

thread_local! {
    /// UI-thread `WINEVENT_OUTOFCONTEXT` hook for `EVENT_OBJECT_CLOAKED..=EVENT_OBJECT_UNCLOAKED`.
    static CLOAK_HOOK: Cell<HWINEVENTHOOK> = const { Cell::new(std::ptr::null_mut()) };
}

/// Installs the UI-thread `EVENT_OBJECT_CLOAKED..=EVENT_OBJECT_UNCLOAKED` WinEvent hook once so
/// virtual-desktop cloak/uncloak wakes even inactive windows and non-activating overlays. Uses
/// `idProcess = 0, idThread = 0` without `WINEVENT_SKIPOWNPROCESS` because Windows filters by the
/// event-generating thread and does not guarantee DWM attributes cloak events to the target HWND's
/// owning thread; `win_event_cloak_proc` drops non-window and untracked HWNDs in O(1).
pub(crate) fn install_cloak_hook() {
    if cloak_hook_installed() {
        return;
    }
    // SAFETY: installs a UI-thread `WINEVENT_OUTOFCONTEXT` hook (`hmod = null`, valid callback,
    // `idProcess = 0, idThread = 0`); `uninstall_cloak_hook` removes it via `UnhookWinEvent`.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_CLOAKED,
            EVENT_OBJECT_UNCLOAKED,
            std::ptr::null_mut(),
            Some(win_event_cloak_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if !hook.is_null() {
        CLOAK_HOOK.with(|slot| slot.set(hook));
    }
}

/// Removes the UI-thread DWM cloak WinEvent hook on event-loop exit.
pub(crate) fn uninstall_cloak_hook() {
    let hook = CLOAK_HOOK.with(|slot| slot.replace(std::ptr::null_mut()));
    if !hook.is_null() {
        // SAFETY: `hook` is a valid non-null handle returned by `SetWinEventHook` on this thread.
        unsafe { UnhookWinEvent(hook); }
    }
}

pub(crate) fn cloak_hook_installed() -> bool {
    CLOAK_HOOK.with(|slot| !slot.get().is_null())
}

unsafe extern "system" fn win_event_cloak_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if !matches!(event, EVENT_OBJECT_CLOAKED | EVENT_OBJECT_UNCLOAKED)
        || id_object != OBJID_WINDOW
        || id_child != CHILDID_SELF as i32
        || hwnd.is_null()
    {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = super::dpi_drag::sample_system_occluded(hwnd);
        super::overlay_window::sample_system_occluded(hwnd);
    }))
    .ok();
}

/// Whether the WTS session is inactive and this thread is not on `Desktop::Other`.
pub(crate) fn is_session_inactive_for_desktop() -> bool {
    super::session_lock::is_session_inactive() && !matches!(desktop(), Desktop::Other)
}

/// What a look found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Found {
    Seen,
    /// Covered in z-order by other opaque windows (or a locked desktop without a WTS lock event).
    Covered,
    /// Minimized, DWM shell/inherited cloaked, or behind an inactive WTS session (`0` polling needed).
    ShellHidden,
}

/// Whether a `DWMWA_CLOAKED` reason bitmask represents shell or inherited cloaking
/// (`DWM_CLOAKED_SHELL | DWM_CLOAKED_INHERITED`), masking out `DWM_CLOAKED_APP` (`0x1`) so Rune's
/// own first-frame/fullscreen cloak never emits false system occlusion.
#[doc(hidden)] pub const fn is_system_cloaked(reason: u32) -> bool {
    (reason & !DWM_CLOAKED_APP) != 0
}

/// Whether `message` is a non-paint Win32 message after which `system_occluded_hwnd` should be
/// re-sampled (real-expose `WM_PAINT` is checked before `next.call()` via `paint_wake`).
pub(crate) const fn is_occlusion_edge_message(message: u32) -> bool {
    matches!(
        message,
        WM_SIZE | WM_WINDOWPOSCHANGED | WM_SHOWWINDOW | WM_ACTIVATE | WM_ACTIVATEAPP | WM_DWMCOLORIZATIONCOLORCHANGED
    )
}

/// Whether `hwnd` is currently occluded by an OS-notified Windows shell or session state: live
/// window (`IsWindow != 0`) AND locked/detached session, minimized, or DWM shell/inherited cloaked
/// (masking out `DWM_CLOAKED_APP`) **when** the cloak WinEvent hook is installed. Returns `false`
/// on `Desktop::Other` so hidden/offscreen capture desktops render unthrottled; if `SetWinEventHook`
/// failed, DWM shell cloaking falls through to `Found::Covered` polling rather than `Cover::System`.
#[doc(hidden)] pub fn system_occluded_hwnd(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `IsWindow`, `IsIconic`, and `DwmGetWindowAttribute` (inside `cloaked`) are read-only
    // Win32 queries; `IsWindow != 0` guards liveness before the remaining calls.
    let hidden = unsafe {
        IsWindow(hwnd) != 0
            && (super::session_lock::is_session_inactive()
                || IsIconic(hwnd) != 0
                || (cloak_hook_installed() && cloaked(hwnd).is_some_and(is_system_cloaked)))
    };
    hidden && !matches!(desktop(), Desktop::Other)
}

/// Whether `window` can be seen now.
#[doc(hidden)] pub fn look(window: &winit::window::Window) -> Found {
    let Some(hwnd) = super::hwnd(window) else { return Found::Seen };
    match desktop() {
        Desktop::Other => return Found::Seen,
        Desktop::Locked => {
            return if super::session_lock::is_session_inactive() {
                Found::ShellHidden
            } else {
                Found::Covered
            };
        }
        Desktop::Shown => {}
    }
    if super::session_lock::is_session_inactive() {
        return Found::ShellHidden;
    }
    // SAFETY: plain queries on a live top-level window.
    unsafe {
        if IsWindowVisible(hwnd) == 0 { return Found::Seen; }
        if IsIconic(hwnd) != 0 {
            return Found::ShellHidden;
        }
        if cloaked(hwnd).is_some_and(is_system_cloaked) {
            return if cloak_hook_installed() { Found::ShellHidden } else { Found::Covered };
        }
    }
    walk(hwnd)
}

/// Where this thread's desktop is, against the one the user sees.
#[doc(hidden)] pub enum Desktop {
    /// It's the one the user sees.
    Shown,
    /// The user's, behind the lock screen or a secure desktop (the input desktop can't be read).
    Locked,
    /// Another one (a harness's hidden desktop): nothing covers it.
    Other,
}

struct DesktopName {
    buf: [u16; 256],
    len: usize,
}

impl DesktopName {
    fn as_slice(&self) -> &[u16] {
        &self.buf[..self.len]
    }
}

fn desktop() -> Desktop {
    // SAFETY: desktop handles this function opens it closes; the thread's own isn't closed.
    unsafe {
        let ours = desktop_name(GetThreadDesktop(GetCurrentThreadId()));
        let ours_slice = ours.as_ref().map(DesktopName::as_slice);
        let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if input.is_null() {
            return if ours_slice == Some(DEFAULT) { Desktop::Locked } else { Desktop::Other };
        }
        let same = desktop_name(input).is_some_and(|name| ours_slice == Some(name.as_slice()));
        CloseDesktop(input);
        if same { Desktop::Shown } else if ours_slice == Some(DEFAULT) { Desktop::Locked } else { Desktop::Other }
    }
}

/// The interactive desktop's name ("Default").
const DEFAULT: &[u16] = &[0x44, 0x65, 0x66, 0x61, 0x75, 0x6C, 0x74];

/// The Windows taskbar window class ("Shell_TrayWnd").
const SHELL_TRAY_WND: &[u16] = &[
    b'S' as u16, b'h' as u16, b'e' as u16, b'l' as u16, b'l' as u16, b'_' as u16,
    b'T' as u16, b'r' as u16, b'a' as u16, b'y' as u16, b'W' as u16, b'n' as u16, b'd' as u16,
];

fn desktop_name(desktop: HDESK) -> Option<DesktopName> {
    if desktop.is_null() { return None; }
    let mut name = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: `name` holds 512 bytes, as passed.
    let ok = unsafe { GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr().cast(), std::mem::size_of_val(&name) as u32, &mut needed) };
    if ok == 0 { return None; }
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(DesktopName { buf: name, len })
}

/// One walk down the z-order to `target`.
fn walk(target: HWND) -> Found {
    struct Walk {
        target: HWND,
        left: HRGN,
        found: Option<Found>,
    }
    unsafe extern "system" fn monitor(_m: HMONITOR, _dc: HDC, rect: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the walk's region; `rect` the monitor's, from the system.
        unsafe {
            let left = data as HRGN;
            let r = &*rect;
            let screen = CreateRectRgn(r.left, r.top, r.right, r.bottom);
            CombineRgn(left, left, screen, RGN_OR);
            DeleteObject(screen);
        }
        TRUE
    }
    unsafe extern "system" fn window(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `Walk` `walk` passes, alive for the enumeration.
        let walk = unsafe { &mut *(data as *mut Walk) };
        if hwnd == walk.target {
            // SAFETY: a live top-level window and the walk's region.
            let shows = bounds(hwnd).is_none_or(|r| unsafe { RectInRegion(walk.left, &r) } != 0);
            walk.found = Some(if shows { Found::Seen } else { Found::Covered });
            return 0;
        }
        if let Some(r) = opaque_rect(hwnd) {
            // SAFETY: regions this walk owns.
            unsafe {
                let rgn = CreateRectRgn(r.left, r.top, r.right, r.bottom);
                CombineRgn(walk.left, walk.left, rgn, RGN_DIFF);
                DeleteObject(rgn);
            }
        }
        TRUE
    }
    // SAFETY: the region is this walk's, deleted below; the callbacks get valid pointers.
    unsafe {
        let left = CreateRectRgn(0, 0, 0, 0);
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(monitor), left as LPARAM);
        let mut walk = Walk { target, left, found: None };
        EnumWindows(Some(window), (&raw mut walk) as LPARAM);
        DeleteObject(left);
        // Not reached (destroyed meanwhile): nothing to hold back.
        walk.found.unwrap_or(Found::Seen)
    }
}

/// The rect an opaque window covers, or None for one that may let what's under it show, as
/// Chromium's `IsWindowVisibleAndFullyOpaque` decides.
fn opaque_rect(hwnd: HWND) -> Option<RECT> {
    // SAFETY: plain queries on a window `EnumWindows` handed over.
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 { return None; }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        // Clicks fall through it.
        if ex & WS_EX_TRANSPARENT != 0 { return None; }
        // Floating windows can be larger than what they draw; the taskbar isn't.
        if (ex & WS_EX_TOOLWINDOW != 0 || GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_POPUP != 0) && !taskbar(hwnd) { return None; }
        if ex & WS_EX_LAYERED != 0 {
            let (mut key, mut alpha, mut flags) = (0u32, 0u8, 0u32);
            // Fails for a window drawn with UpdateLayeredWindow: per-pixel alpha.
            if GetLayeredWindowAttributes(hwnd, &mut key, &mut alpha, &mut flags) == 0 { return None; }
            if flags & LWA_COLORKEY != 0 || (flags & LWA_ALPHA != 0 && alpha < 255) { return None; }
        }
        let rgn = CreateRectRgn(0, 0, 0, 0);
        let shape = GetWindowRgn(hwnd, rgn);
        DeleteObject(rgn);
        if shape == COMPLEXREGION { return None; }
        // Shown to no one: on another virtual desktop, or a shell window kept for later.
        if cloaked(hwnd).is_some_and(|c| c != 0) { return None; }
        let mut r = bounds(hwnd)?;
        if r.right <= r.left || r.bottom <= r.top { return None; }
        let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
        placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(hwnd, &mut placement) != 0 && placement.showCmd == SW_MAXIMIZE as u32 {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
                let w = info.rcWork;
                r = RECT { left: r.left.max(w.left), top: r.top.max(w.top), right: r.right.min(w.right), bottom: r.bottom.min(w.bottom) };
            }
        }
        Some(r)
    }
}

/// The rect DWM draws a window in, without its invisible resize borders.
fn bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `r` is a RECT, as the attribute's size says.
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32, (&raw mut r).cast(), std::mem::size_of::<RECT>() as u32) };
    (hr >= 0).then_some(r)
}

/// Why DWM keeps a window off screen, if it does: `DWM_CLOAKED_SHELL` for another virtual
/// desktop, `DWM_CLOAKED_APP` for its app's own cloak.
fn cloaked(hwnd: HWND) -> Option<u32> {
    let mut why = 0u32;
    // SAFETY: `why` is a u32, as the attribute's size says.
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&raw mut why).cast(), 4) };
    (hr >= 0).then_some(why)
}

fn taskbar(hwnd: HWND) -> bool {
    let mut class = [0u16; 32];
    // SAFETY: `class` holds 32 characters, as passed.
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    n > 0 && &class[..n as usize] == SHELL_TRAY_WND
}

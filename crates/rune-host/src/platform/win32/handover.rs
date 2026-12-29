//! Win32 window-host side of live, window-preserving update handover (`RestartStyle::Handover`).
//!
//! - **Outgoing process:** [`register`] installs [`HandoverHost`] callbacks with
//!   `rune_core::handover`. `prepare` inspects this process's top-level windows via read-only
//!   Win32 queries (safe from `rune-update`'s background worker thread), requires a single
//!   visible, uncloaked, ordinary, non-minimized, non-fullscreen window, freezes Rune input
//!   (without calling `EnableWindow(FALSE)`, which would drop foreground rights and flash an
//!   inactive titlebar), and returns its physical-pixel outer `RECT`. `yield_activation` passes
//!   foreground permission to the replacement via `AllowSetForegroundWindow`.
//! - **Incoming process:** [`apply_incoming_placement`] moves the hidden replacement window to the
//!   outgoing window's exact physical-pixel outer rect, disables DWM open transitions, and orders
//!   it directly beneath the outgoing `HWND` with `SWP_NOACTIVATE`. Once Frame 1 presents and
//!   `'R'` is written, [`on_first_frame_presented`] waits off-thread for `'P'`/`'A'`, restores
//!   DWM transitions, takes foreground only when the outgoing window was active (leaving z-order
//!   untouched beneath the exiting old window otherwise), and sends `'K'`.

#![allow(unsafe_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_core::handover::{HandoverHost, HandoverWindow, PromoteSignal};
use rune_win32::Win32::Foundation::{HWND, LPARAM, RECT};
use rune_win32::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_TRANSITIONS_FORCEDISABLED, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use rune_win32::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use rune_win32::Win32::System::Threading::GetCurrentProcessId;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
    GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use rune_win32::core::BOOL;
use winit::window::Window;

/// Bounded wait for the outgoing process's post-frame `'P'`/`'A'` signal.
const PROMOTE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
struct IncomingTarget {
    hwnd: usize,
    anchor: usize,
    was_active: bool,
}

static PROMOTE_STARTED: AtomicBool = AtomicBool::new(false);
static INCOMING_TARGET: Mutex<Option<IncomingTarget>> = Mutex::new(None);

/// Snapshot of one top-level window belonging to this process, used by [`select_eligible_window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowCandidate {
    pub(crate) hwnd_addr: usize,
    pub(crate) visible: bool,
    pub(crate) cloaked: bool,
    pub(crate) owned: bool,
    pub(crate) overlay: bool,
    pub(crate) console: bool,
    pub(crate) style: u32,
    pub(crate) ex_style: u32,
    pub(crate) minimized: bool,
    pub(crate) rect: (i32, i32, i32, i32),
    pub(crate) monitor_rect: Option<(i32, i32, i32, i32)>,
    pub(crate) foreground: bool,
}

impl WindowCandidate {
    fn is_ordinary(&self) -> bool {
        if !self.visible || self.cloaked || self.owned || self.overlay || self.console {
            return false;
        }
        is_ordinary_ex_style(self.ex_style)
    }

    fn is_fullscreen(&self) -> bool {
        let Some((ml, mt, mr, mb)) = self.monitor_rect else {
            return false;
        };
        let (l, t, r, b) = self.rect;
        let has_caption = (self.style & WS_CAPTION) == WS_CAPTION;
        !has_caption && l <= ml && t <= mt && r >= mr && b >= mb
    }
}

/// Returns `true` when `ex_style` belongs to a normal-level, activatable, non-tool app window.
#[inline]
pub(crate) fn is_ordinary_ex_style(ex_style: u32) -> bool {
    if (ex_style & (WS_EX_NOACTIVATE | WS_EX_TOPMOST)) != 0 {
        return false;
    }
    (ex_style & WS_EX_TOOLWINDOW) == 0 || (ex_style & WS_EX_APPWINDOW) != 0
}

/// Selects the single handover-eligible window from `candidates`, or returns `None` when zero,
/// multiple, minimized, or fullscreen ordinary windows are present.
pub(crate) fn select_eligible_window(candidates: &[WindowCandidate]) -> Option<HandoverWindow> {
    let mut chosen: Option<&WindowCandidate> = None;
    for cand in candidates {
        if !cand.is_ordinary() {
            continue;
        }
        if chosen.is_some() {
            return None;
        }
        chosen = Some(cand);
    }
    let cand = chosen?;
    if cand.minimized || cand.is_fullscreen() {
        return None;
    }
    let (l, t, r, b) = cand.rect;
    let width = r.checked_sub(l)?;
    let height = b.checked_sub(t)?;
    if width <= 0 || height <= 0 {
        return None;
    }
    let window_number = i64::try_from(cand.hwnd_addr).ok().filter(|&n| n > 0)?;
    let win = HandoverWindow {
        window_number,
        x: f64::from(l),
        y: f64::from(t),
        width: f64::from(width),
        height: f64::from(height),
        was_active: cand.foreground,
    };
    win.is_valid().then_some(win)
}

/// Suppresses initial focus when revealing a deferred first-present window during an incoming
/// handover so the replacement stays quietly beneath the outgoing window until promoted.
#[inline]
#[doc(hidden)]
pub fn first_present_focus(requested_focus: bool, is_handover_target: bool) -> bool {
    requested_focus && !is_handover_target
}

/// Registers the Win32 window-host handover callbacks with `rune_core::handover`.
#[doc(hidden)]
pub fn register() {
    rune_core::handover::register_host(HandoverHost {
        prepare,
        yield_activation,
        abort,
    });
}

/// Returns `true` when an incoming handover still has a pending window placement to apply.
#[inline]
#[doc(hidden)]
pub fn has_pending_placement() -> bool {
    rune_core::handover::has_pending_window()
}

/// Returns `true` when `window` is the active incoming handover target (or can consume a pending
/// incoming placement). Fast-paths on a single atomic load when no handover is incoming.
#[doc(hidden)]
pub fn is_incoming_window(window: &Window) -> bool {
    if !rune_core::handover::is_incoming() {
        return false;
    }
    let Some(hwnd) = super::hwnd(window) else {
        return false;
    };
    let addr = hwnd.addr();
    let target = *INCOMING_TARGET.lock().unwrap_or_else(|e| e.into_inner());
    target.is_some_and(|t| t.hwnd == addr)
        || (has_pending_placement() && is_ordinary_hwnd(hwnd))
}

/// Applies the outgoing window's exact physical-pixel outer rect to `window` while still hidden,
/// disables DWM open transitions, and orders it directly beneath the outgoing `HWND` without
/// activating.
#[doc(hidden)]
pub fn apply_incoming_placement(window: &Window) -> bool {
    if !has_pending_placement() {
        return false;
    }
    let Some(hwnd) = super::hwnd(window) else {
        return false;
    };
    if !is_ordinary_hwnd(hwnd) {
        return false;
    }
    let Some((_old_pid, placement)) = rune_core::handover::take_incoming_window() else {
        return false;
    };
    let Ok(anchor_addr) = usize::try_from(placement.window_number) else {
        return false;
    };
    let x = placement.x.round() as i32;
    let y = placement.y.round() as i32;
    let w = placement.width.round() as i32;
    let h = placement.height.round() as i32;
    if w <= 0 || h <= 0 {
        return false;
    }
    let anchor: HWND = std::ptr::with_exposed_provenance_mut(anchor_addr);
    set_hwnd_transitions_disabled(hwnd, true);
    let (insert_after, flags) = if super::is_live_hwnd(anchor) {
        (anchor, SWP_NOACTIVATE | SWP_NOOWNERZORDER)
    } else {
        (std::ptr::null_mut(), SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER)
    };
    // SAFETY: `hwnd` is a live window owned by this thread; `insert_after` is either a live
    // top-level `HWND` (checked above) or null with `SWP_NOZORDER`.
    unsafe {
        let _ = SetWindowPos(hwnd, insert_after, x, y, w, h, flags);
    }
    let target = IncomingTarget {
        hwnd: hwnd.addr(),
        anchor: anchor_addr,
        was_active: placement.was_active,
    };
    *INCOMING_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
    true
}

/// Shows `window` directly beneath the outgoing handover window without activating when `window`
/// is the active incoming handover target (or consumes a pending placement first). Returns `false`
/// for all normal windows so callers fall through to `window.set_visible(true)`.
#[doc(hidden)]
pub fn show_incoming_underneath(window: &Window) -> bool {
    if !rune_core::handover::is_incoming() {
        return false;
    }
    let Some(hwnd) = super::hwnd(window) else {
        return false;
    };
    let addr = hwnd.addr();
    let mut target = *INCOMING_TARGET.lock().unwrap_or_else(|e| e.into_inner());
    if target.is_none() && apply_incoming_placement(window) {
        target = *INCOMING_TARGET.lock().unwrap_or_else(|e| e.into_inner());
    }
    let Some(target) = target.filter(|t| t.hwnd == addr) else {
        return false;
    };
    let anchor: HWND = std::ptr::with_exposed_provenance_mut(target.anchor);
    let base = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW;
    let (insert_after, flags) = if super::is_live_hwnd(anchor) {
        (anchor, base)
    } else {
        (std::ptr::null_mut(), base | SWP_NOZORDER)
    };
    // SAFETY: `hwnd` is a live window owned by this thread; `SWP_NOACTIVATE | SWP_SHOWWINDOW`
    // reveals it without stealing foreground focus, directly beneath `anchor` when still live.
    unsafe {
        let _ = SetWindowPos(hwnd, insert_after, 0, 0, 0, 0, flags);
    }
    true
}

/// Called once Frame 1 has been presented and `'R'` has been written to the handover pipe.
/// Waits off the UI thread for the outgoing process's promotion or abort byte.
#[doc(hidden)]
pub fn on_first_frame_presented() {
    if !rune_core::handover::is_incoming() {
        return;
    }
    if PROMOTE_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("rune-handover-promote".to_owned())
        .spawn(|| match rune_core::handover::wait_for_promote(PROMOTE_WAIT_TIMEOUT) {
            PromoteSignal::Abort => std::process::exit(0),
            PromoteSignal::Promote | PromoteSignal::Closed => promote_incoming(),
        });
    if spawned.is_err() {
        promote_incoming();
    }
}

fn promote_incoming() {
    let target = INCOMING_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(target) = target {
        let hwnd: HWND = std::ptr::with_exposed_provenance_mut(target.hwnd);
        if super::is_live_hwnd(hwnd) {
            set_hwnd_transitions_disabled(hwnd, false);
            if target.was_active {
                // Outgoing process granted foreground rights via `AllowSetForegroundWindow`.
                // When the user switched to another app mid-handover, `take_foreground` returns
                // `false` without stealing focus.
                let _ = super::cloak::take_foreground(hwnd);
            }
        }
    }
    rune_core::handover::send_promoted_ack();
}

fn set_hwnd_transitions_disabled(hwnd: HWND, disabled: bool) {
    let value = i32::from(disabled);
    // SAFETY: `DWMWA_TRANSITIONS_FORCEDISABLED` reads one `BOOL` (4 bytes) for a live `HWND`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            (&raw const value).cast(),
            4,
        );
    }
}

fn is_ordinary_hwnd(hwnd: HWND) -> bool {
    if !super::is_live_hwnd(hwnd) || super::is_overlay(hwnd) {
        return false;
    }
    // SAFETY: read-only Win32 queries on a live `HWND`.
    unsafe {
        if !GetWindow(hwnd, GW_OWNER).is_null() {
            return false;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        is_ordinary_ex_style(ex_style)
    }
}

struct EnumCtx {
    pid: u32,
    foreground: usize,
    candidates: Vec<WindowCandidate>,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx_ptr = std::ptr::with_exposed_provenance_mut::<EnumCtx>(lparam as usize);
    // SAFETY: `ctx_ptr` points to the stack-owned `EnumCtx` in `collect_candidates`, which is
    // exclusively borrowed for the synchronous `EnumWindows` call and never re-entered.
    let pid = unsafe { (&raw const (*ctx_ptr).pid).read() };
    let mut win_pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` is a read-only query on `hwnd`.
    unsafe {
        GetWindowThreadProcessId(hwnd, &raw mut win_pid);
    }
    if win_pid != pid {
        return 1;
    }
    // SAFETY: all calls below are read-only Win32 queries on a top-level `HWND` owned by `pid`.
    let cand = unsafe {
        let visible = IsWindowVisible(hwnd) != 0;
        if !visible {
            return 1;
        }
        let mut cloaked_val = 0u32;
        let cloaked = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked_val).cast(),
            4,
        ) >= 0
            && cloaked_val != 0;
        let owned = !GetWindow(hwnd, GW_OWNER).is_null();
        let overlay = super::is_overlay(hwnd);
        let console = is_console_window(hwnd);
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let minimized = IsIconic(hwnd) != 0;
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &raw mut rect) == 0 {
            return 1;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let monitor_rect = if !monitor.is_null() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..MONITORINFO::default()
            };
            if GetMonitorInfoW(monitor, &raw mut mi) != 0 {
                Some((
                    mi.rcMonitor.left,
                    mi.rcMonitor.top,
                    mi.rcMonitor.right,
                    mi.rcMonitor.bottom,
                ))
            } else {
                None
            }
        } else {
            None
        };
        let foreground = (&raw const (*ctx_ptr).foreground).read();
        let hwnd_addr = hwnd.expose_provenance();
        WindowCandidate {
            hwnd_addr,
            visible,
            cloaked,
            owned,
            overlay,
            console,
            style,
            ex_style,
            minimized,
            rect: (rect.left, rect.top, rect.right, rect.bottom),
            monitor_rect,
            foreground: hwnd_addr == foreground && foreground != 0,
        }
    };
    // SAFETY: `ctx_ptr` is exclusively owned by the synchronous `EnumWindows` invocation.
    unsafe {
        (*ctx_ptr).candidates.push(cand);
    }
    1
}

fn is_console_window(hwnd: HWND) -> bool {
    let mut buf = [0u16; 32];
    // SAFETY: `buf` is a valid writable UTF-16 buffer of length 32.
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..len as usize]);
    name == "ConsoleWindowClass"
}

fn collect_candidates() -> Vec<WindowCandidate> {
    // SAFETY: read-only process/foreground queries and synchronous `EnumWindows` with a
    // stack-allocated `EnumCtx` whose provenance is exposed strictly for the call.
    unsafe {
        let mut ctx = EnumCtx {
            pid: GetCurrentProcessId(),
            foreground: GetForegroundWindow().addr(),
            candidates: Vec::new(),
        };
        let _ = EnumWindows(Some(enum_proc), (&raw mut ctx).expose_provenance() as LPARAM);
        ctx.candidates
    }
}

fn prepare() -> Option<HandoverWindow> {
    let candidates = collect_candidates();
    let window = select_eligible_window(&candidates)?;
    rune_core::handover::set_input_frozen(true);
    Some(window)
}

fn yield_activation(child_pid: i32, was_active: bool) {
    let pid = child_pid as u32;
    if was_active && pid != 0 {
        // SAFETY: grants foreground-window permission to the newly spawned replacement PID.
        unsafe {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
}

fn abort() {
    rune_core::handover::set_input_frozen(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal(hwnd_addr: usize) -> WindowCandidate {
        WindowCandidate {
            hwnd_addr,
            visible: true,
            cloaked: false,
            owned: false,
            overlay: false,
            console: false,
            style: WS_CAPTION,
            ex_style: 0,
            minimized: false,
            rect: (100, 80, 1380, 880),
            monitor_rect: Some((0, 0, 1920, 1080)),
            foreground: true,
        }
    }

    #[test]
    fn selects_single_ordinary_window_and_ignores_auxiliary_windows() {
        assert_eq!(select_eligible_window(&[]), None);

        let mut tool = normal(0x200);
        tool.ex_style = WS_EX_TOOLWINDOW;
        let mut topmost = normal(0x300);
        topmost.ex_style = WS_EX_TOPMOST;
        let mut noact = normal(0x400);
        noact.ex_style = WS_EX_NOACTIVATE;
        let mut owned = normal(0x500);
        owned.owned = true;
        let mut cloaked = normal(0x600);
        cloaked.cloaked = true;
        let mut overlay = normal(0x700);
        overlay.overlay = true;
        let mut console = normal(0x800);
        console.console = true;
        let mut hidden = normal(0x900);
        hidden.visible = false;

        let got = select_eligible_window(&[
            tool,
            topmost,
            noact,
            owned,
            cloaked,
            overlay,
            console,
            hidden,
            normal(0x100),
        ])
        .expect("single ordinary window");
        assert_eq!(
            got,
            HandoverWindow {
                window_number: 0x100,
                x: 100.0,
                y: 80.0,
                width: 1280.0,
                height: 800.0,
                was_active: true,
            }
        );

        let mut inactive = normal(0x100);
        inactive.foreground = false;
        assert!(!select_eligible_window(&[inactive]).unwrap().was_active);
    }

    #[test]
    fn rejects_multiple_minimized_fullscreen_and_empty_windows() {
        assert_eq!(select_eligible_window(&[normal(0x100), normal(0x200)]), None);

        let mut min = normal(0x100);
        min.minimized = true;
        assert_eq!(select_eligible_window(&[min]), None);

        let mut fs = normal(0x100);
        fs.style = 0;
        fs.rect = (0, 0, 1920, 1080);
        assert_eq!(select_eligible_window(&[fs]), None);

        // Borderless window smaller than monitor remains eligible.
        let mut borderless = normal(0x100);
        borderless.style = 0;
        borderless.rect = (50, 50, 1200, 800);
        assert!(select_eligible_window(&[borderless]).is_some());

        let mut empty = normal(0x100);
        empty.rect = (10, 10, 10, 50);
        assert_eq!(select_eligible_window(&[empty]), None);

        assert!(!first_present_focus(true, true));
        assert!(first_present_focus(true, false));
        assert!(!first_present_focus(false, false));
    }
}

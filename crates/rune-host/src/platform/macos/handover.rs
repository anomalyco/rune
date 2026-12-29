//! macOS live, window-preserving update handover integration (`rune-host` side).
//!
//! Uses only public AppKit APIs (`NSApplication.windows`, `setActivationPolicy:`,
//! `yieldActivationToApplication:`, `NSRunningApplication.activateFromApplication:options:`,
//! `NSWindow.frame`, `setFrame:display:`, `orderWindow:relativeTo:`, `makeKeyAndOrderFront:`).

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use rune_core::handover::{HandoverHost, HandoverWindow, PromoteSignal};
use rune_objc::app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSRunningApplication, NSWindow,
    NSWindowOrderingMode, NSWindowStyleMask,
};
use rune_objc::foundation::NSThread;
use rune_objc::{
    BOOL, NSPoint, NSRect, NSSize, Retained, autoreleasepool, class, from_objc_bool, msg_send,
};
use winit::platform::macos::WindowExtMacOS;
use winit::window::Window;

const MAIN_PREPARE_TIMEOUT: Duration = Duration::from_secs(2);
const MAIN_YIELD_TIMEOUT: Duration = Duration::from_secs(1);
const PROMOTE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
/// `NSApplicationActivateIgnoringOtherApps` (fallback flag for macOS < 14).
const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;

#[derive(Clone, Copy, Debug)]
struct IncomingTarget {
    old_pid: u32,
    was_active: bool,
    window_number: isize,
}

/// Snapshot of one visible, top-level, non-panel window inspected during handover preflight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowCandidate {
    pub window_number: i64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub fullscreen: bool,
    pub miniaturized: bool,
}

/// Selects the single eligible window for live handover, or `None` to fall back to a standard
/// restart (zero windows, multiple windows, fullscreen, minimized, or invalid geometry).
pub(crate) fn select_handover_window(
    candidates: &[WindowCandidate],
    was_active: bool,
) -> Option<HandoverWindow> {
    let [only] = candidates else {
        return None;
    };
    if only.fullscreen || only.miniaturized {
        return None;
    }
    let win = HandoverWindow {
        window_number: only.window_number,
        x: only.x,
        y: only.y,
        width: only.width,
        height: only.height,
        was_active,
    };
    win.is_valid().then_some(win)
}

static WANT_REGULAR: AtomicBool = AtomicBool::new(true);
static PROMOTE_STARTED: AtomicBool = AtomicBool::new(false);
static INCOMING_TARGET: Mutex<Option<IncomingTarget>> = Mutex::new(None);

/// Registers the macOS window-host handover callbacks with `rune_core::handover`.
#[doc(hidden)]
pub fn register() {
    rune_core::handover::register_host(HandoverHost {
        prepare,
        yield_activation,
        abort,
    });
}

/// Records whether this app normally runs with `NSApplicationActivationPolicy::Regular` (a Dock
/// icon) once an incoming handover finishes drawing its first frame.
#[doc(hidden)]
pub fn note_launch_regular(regular: bool) {
    WANT_REGULAR.store(regular, Ordering::Release);
}

/// Returns `true` when an incoming handover still has a pending window placement to apply.
#[doc(hidden)]
pub fn has_pending_placement() -> bool {
    rune_core::handover::has_pending_window()
}

/// Applies the outgoing window's exact AppKit frame to `window` and orders it directly beneath the
/// outgoing window without stealing focus or activating the app.
#[doc(hidden)]
pub fn apply_incoming_placement(window: &Window) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some((old_pid, placement)) = rune_core::handover::take_incoming_window() else {
        return false;
    };
    let Some(ns) = super::ns_window(window) else {
        return false;
    };
    let Ok(anchor) = isize::try_from(placement.window_number) else {
        return false;
    };
    window.cancel_pending_hide();
    autoreleasepool(|| {
        let frame = NSRect {
            origin: NSPoint {
                x: placement.x,
                y: placement.y,
            },
            size: NSSize {
                width: placement.width,
                height: placement.height,
            },
        };
        ns.set_frame(frame, false);
        ns.order_window(NSWindowOrderingMode::Below, anchor);
        if !ns.is_visible() {
            ns.order_front(None);
        }
        let target = IncomingTarget {
            old_pid,
            was_active: placement.was_active,
            window_number: ns.window_number(),
        };
        *INCOMING_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
    });
    true
}

/// Called once Frame 1 has been presented and `'R'` has been written to the readiness pipe.
/// Waits off the main thread for the outgoing process's promotion signal, then promotes this
/// process's Dock policy and activates its already-drawn window on the main thread.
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
            PromoteSignal::Promote | PromoteSignal::Closed => {
                rune_core::main_queue::on_main(promote_on_main);
            }
        });
    if spawned.is_err() {
        rune_core::main_queue::on_main(promote_on_main);
    }
}

fn promote_on_main() {
    if !NSThread::is_main_thread() {
        return;
    }
    let target = INCOMING_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    autoreleasepool(|| {
        if WANT_REGULAR.load(Ordering::Acquire) {
            super::set_dock_icon(true);
        }
        // SAFETY: `NSThread::is_main_thread()` was verified above.
        let app = unsafe { NSApplication::shared_application() };
        let win = target
            .and_then(|t| find_window_by_number(&app, t.window_number))
            .or_else(|| first_visible_ordinary_window(&app));
        let was_active = target.is_none_or(|t| t.was_active);
        if was_active {
            if let Some(old_pid) = target.map(|t| t.old_pid).filter(|&p| p != 0)
                && let Some(old_app) = NSRunningApplication::with_process_identifier(old_pid as i32)
            {
                let current = NSRunningApplication::current_application();
                let _ = current.activate_from_application(&old_app, ACTIVATE_IGNORING_OTHER_APPS);
            }
            app.activate();
            if let Some(win) = win {
                win.make_key_and_order_front(None);
            }
        } else if let Some(win) = win {
            win.order_front(None);
        }
    });
    rune_core::handover::send_promoted_ack();
}

fn run_on_main_sync<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if NSThread::is_main_thread() {
        return Some(f());
    }
    let (tx, rx) = mpsc::channel();
    rune_core::main_queue::on_main(move || {
        tx.send(f()).ok();
    });
    rx.recv_timeout(timeout).ok()
}

fn prepare() -> Option<HandoverWindow> {
    run_on_main_sync(MAIN_PREPARE_TIMEOUT, prepare_on_main).flatten()
}

fn prepare_on_main() -> Option<HandoverWindow> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let selected = autoreleasepool(|| {
        // SAFETY: `NSThread::is_main_thread()` was verified above.
        let app = unsafe { NSApplication::shared_application() };
        let was_active = app.is_active();
        let windows = app.windows();
        let panel_cls = class!(NSPanel);
        let mut candidates = Vec::new();
        for idx in 0..windows.count() {
            let Some(raw) = windows.object_at_index(idx) else {
                continue;
            };
            // SAFETY: `NSApplication.windows` contains only `NSWindow` (and subclass) instances.
            let win: Retained<NSWindow> = unsafe { raw.cast() };
            if !win.is_visible() && !win.is_miniaturized() {
                continue;
            }
            // SAFETY: `win` is a valid `NSWindow` and `panel_cls` is the `NSPanel` class object.
            let is_panel: BOOL = unsafe { msg_send![&win, isKindOfClass: panel_cls] };
            if from_objc_bool(is_panel) || win.parent_window().is_some() {
                continue;
            }
            let frame = win.frame();
            let style = win.style_mask();
            candidates.push(WindowCandidate {
                window_number: win.window_number() as i64,
                x: frame.origin.x,
                y: frame.origin.y,
                width: frame.size.width,
                height: frame.size.height,
                fullscreen: style.contains(NSWindowStyleMask::FullScreen),
                miniaturized: win.is_miniaturized(),
            });
        }
        select_handover_window(&candidates, was_active)
    })?;
    rune_core::handover::set_input_frozen(true);
    Some(selected)
}

fn yield_activation(child_pid: i32, was_active: bool) {
    let _ = run_on_main_sync(MAIN_YIELD_TIMEOUT, move || {
        if !NSThread::is_main_thread() {
            return;
        }
        autoreleasepool(|| {
            // SAFETY: `NSThread::is_main_thread()` was verified above.
            let app = unsafe { NSApplication::shared_application() };
            if was_active
                && child_pid > 0
                && let Some(target) = NSRunningApplication::with_process_identifier(child_pid)
            {
                let _ = app.yield_activation_to_application(&target);
            }
            // Drop the outgoing Dock tile before signaling the replacement to promote to Regular
            // so both processes never display a Dock icon simultaneously. Existing visible
            // `NSWindow`s stay on screen under `Accessory` until this process exits.
            let _ = app.set_activation_policy(NSApplicationActivationPolicy::Accessory);
        });
    });
}

fn abort() {
    rune_core::handover::set_input_frozen(false);
}

fn find_window_by_number(app: &NSApplication, number: isize) -> Option<Retained<NSWindow>> {
    if number <= 0 {
        return None;
    }
    let windows = app.windows();
    for idx in 0..windows.count() {
        let Some(raw) = windows.object_at_index(idx) else {
            continue;
        };
        // SAFETY: `NSApplication.windows` contains only `NSWindow` instances.
        let win: Retained<NSWindow> = unsafe { raw.cast() };
        if win.window_number() == number {
            return Some(win);
        }
    }
    None
}

fn first_visible_ordinary_window(app: &NSApplication) -> Option<Retained<NSWindow>> {
    let windows = app.windows();
    let panel_cls = class!(NSPanel);
    for idx in 0..windows.count() {
        let Some(raw) = windows.object_at_index(idx) else {
            continue;
        };
        // SAFETY: `NSApplication.windows` contains only `NSWindow` instances.
        let win: Retained<NSWindow> = unsafe { raw.cast() };
        // SAFETY: `win` is a valid `NSWindow` and `panel_cls` is the `NSPanel` class object.
        let is_panel: BOOL = unsafe { msg_send![&win, isKindOfClass: panel_cls] };
        if win.is_visible() && !from_objc_bool(is_panel) && win.parent_window().is_none() {
            return Some(win);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal(window_number: i64) -> WindowCandidate {
        WindowCandidate {
            window_number,
            x: 100.0,
            y: 200.0,
            width: 900.0,
            height: 600.0,
            fullscreen: false,
            miniaturized: false,
        }
    }

    #[test]
    fn selects_only_single_normal_window() {
        assert_eq!(select_handover_window(&[], true), None);
        assert_eq!(select_handover_window(&[normal(1), normal(2)], true), None);

        let mut fs = normal(1);
        fs.fullscreen = true;
        assert_eq!(select_handover_window(&[fs], true), None);

        let mut mini = normal(1);
        mini.miniaturized = true;
        assert_eq!(select_handover_window(&[mini], true), None);

        assert_eq!(select_handover_window(&[normal(0)], true), None);

        let picked = select_handover_window(&[normal(77)], false).expect("single normal window");
        assert_eq!(picked.window_number, 77);
        assert_eq!(picked.width, 900.0);
        assert!(!picked.was_active);
    }
}

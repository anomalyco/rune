//! macOS live, window-preserving update handover integration (`rune-host` side).
//!
//! Uses only public AppKit APIs (`NSApplication.windows`, `setActivationPolicy:`,
//! `yieldActivationToApplication:`, `NSRunningApplication.activateFromApplication:options:`,
//! `NSWindow.frame`, `setFrame:display:`, `orderWindow:relativeTo:`, `makeKeyAndOrderFront:`).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_core::handover::{
    ActiveSpaceCallback, HandoverHost, HandoverSpaceHost, HandoverWindow, PromoteSignal,
};
use rune_objc::app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSRunningApplication, NSWindow,
    NSWindowAnimationBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use rune_objc::foundation::NSThread;
use rune_objc::{
    BOOL, Class, NSInteger, NSPoint, NSRect, NSSize, Retained, autoreleasepool, class,
    from_objc_bool, msg_send,
};
use winit::platform::macos::WindowExtMacOS;
use winit::window::Window;

use crate::window::displays::watch::macos::MacActiveSpaceWatch;

const MAIN_PREPARE_TIMEOUT: Duration = Duration::from_secs(2);
const MAIN_YIELD_TIMEOUT: Duration = Duration::from_secs(1);
const PROMOTE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
/// `NSApplicationActivateIgnoringOtherApps` (fallback flag for macOS < 14).
const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;
/// `NSNormalWindowLevel` (`kCGNormalWindowLevel`, public AppKit/CoreGraphics constant).
pub(crate) const NORMAL_WINDOW_LEVEL: NSInteger = 0;

/// Returns `true` for a top-level, non-panel window at [`NORMAL_WINDOW_LEVEL`].
///
/// Excludes AppKit-owned auxiliary windows that appear in `NSApplication.windows`, such as menu
/// bar status-item windows (level 25), menus, tooltips, and floating overlays.
#[inline]
pub(crate) const fn is_ordinary_window_attrs(
    is_panel: bool,
    level: NSInteger,
    has_parent: bool,
) -> bool {
    !is_panel && level == NORMAL_WINDOW_LEVEL && !has_parent
}

/// Resolves whether releasing a `defer_first_present` hold should request focus immediately.
///
/// When an incoming handover will place the window beneath the outgoing one, focus is suppressed
/// on reveal so post-frame promotion decides whether to activate based on the outgoing app's state.
#[inline]
#[doc(hidden)]
pub const fn first_present_focus(requested_focus: bool, will_apply_handover: bool) -> bool {
    requested_focus && !will_apply_handover
}

fn is_ordinary_window(win: &Retained<NSWindow>, panel_cls: &Class) -> bool {
    // SAFETY: `win` is a valid `NSWindow` and `panel_cls` is the `NSPanel` class object.
    let is_panel: BOOL = unsafe { msg_send![win, isKindOfClass: panel_cls] };
    is_ordinary_window_attrs(from_objc_bool(is_panel), win.level(), win.parent_window().is_some())
}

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
    pub on_active_space: bool,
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

/// Returns `true` when `candidates` contains a single handover-eligible window and that window is
/// currently on an inactive Space (`!NSWindow.isOnActiveSpace`).
pub(crate) fn is_handover_candidate_on_inactive_space(candidates: &[WindowCandidate]) -> bool {
    let [only] = candidates else {
        return false;
    };
    select_handover_window(candidates, false).is_some() && !only.on_active_space
}

static WANT_REGULAR: AtomicBool = AtomicBool::new(true);
static PROMOTE_STARTED: AtomicBool = AtomicBool::new(false);
static INCOMING_TARGET: Mutex<Option<IncomingTarget>> = Mutex::new(None);
static SPACE_WAITER: Mutex<Option<ActiveSpaceCallback>> = Mutex::new(None);

thread_local! {
    /// Main-thread-only `NSWorkspaceActiveSpaceDidChangeNotification` observer armed while a
    /// handover is waiting for the outgoing window's Space to become active.
    static SPACE_WATCH: RefCell<Option<MacActiveSpaceWatch>> = const { RefCell::new(None) };
}

/// Registers the macOS window-host handover callbacks with `rune_core::handover`.
#[doc(hidden)]
pub fn register() {
    rune_core::handover::register_host(HandoverHost {
        prepare,
        yield_activation,
        abort,
    });
    rune_core::handover::register_space_host(HandoverSpaceHost {
        is_on_inactive_space,
        watch_active_space,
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

/// Returns `true` when `window` is eligible to consume a pending incoming handover placement.
/// Fast-paths on a single atomic load when no handover is incoming.
#[doc(hidden)]
pub fn can_apply_incoming_placement(window: &Window) -> bool {
    if !has_pending_placement() || !NSThread::is_main_thread() {
        return false;
    }
    let Some(ns) = super::ns_window(window) else {
        return false;
    };
    autoreleasepool(|| is_ordinary_window(&ns, class!(NSPanel)))
}

/// Applies the outgoing window's exact AppKit frame to `window` and orders it directly beneath the
/// outgoing window without opening animation, stealing focus, or activating the app.
#[doc(hidden)]
pub fn apply_incoming_placement(window: &Window) -> bool {
    if !has_pending_placement() || !NSThread::is_main_thread() {
        return false;
    }
    let Some(ns) = super::ns_window(window) else {
        return false;
    };
    if !autoreleasepool(|| is_ordinary_window(&ns, class!(NSPanel))) {
        return false;
    }
    let Some((old_pid, placement)) = rune_core::handover::take_incoming_window() else {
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
        // Suppress AppKit's opening zoom while ordering beneath the outgoing window, then restore
        // the window's prior animation behavior.
        let prev_animation = ns.animation_behavior();
        ns.set_animation_behavior(NSWindowAnimationBehavior::None);
        ns.set_frame(frame, false);
        ns.order_window(NSWindowOrderingMode::Below, anchor);
        if !ns.is_visible() {
            ns.order_front(None);
        }
        ns.set_animation_behavior(prev_animation);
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
        .take()
        .or_else(|| {
            rune_core::handover::take_incoming_window().map(|(old_pid, p)| IncomingTarget {
                old_pid,
                was_active: p.was_active,
                window_number: 0,
            })
        });
    autoreleasepool(|| {
        if WANT_REGULAR.load(Ordering::Acquire) {
            super::set_dock_icon(true);
        }
        // SAFETY: `NSThread::is_main_thread()` was verified above.
        let app = unsafe { NSApplication::shared_application() };
        let win = target
            .and_then(|t| find_window_by_number(&app, t.window_number))
            .or_else(|| first_visible_ordinary_window(&app));
        let was_active = target.is_some_and(|t| t.was_active);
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

fn collect_candidates(app: &NSApplication) -> Vec<WindowCandidate> {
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
        if !is_ordinary_window(&win, panel_cls) {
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
            on_active_space: win.is_on_active_space(),
        });
    }
    candidates
}

fn is_on_inactive_space() -> bool {
    run_on_main_sync(MAIN_PREPARE_TIMEOUT, is_on_inactive_space_on_main).unwrap_or(false)
}

fn is_on_inactive_space_on_main() -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    autoreleasepool(|| {
        // SAFETY: `NSThread::is_main_thread()` was verified above.
        let app = unsafe { NSApplication::shared_application() };
        is_handover_candidate_on_inactive_space(&collect_candidates(&app))
    })
}

fn watch_active_space(callback: Option<ActiveSpaceCallback>) {
    let installing = callback.is_some();
    *SPACE_WAITER.lock().unwrap_or_else(|e| e.into_inner()) = callback;
    let task: fn() = if installing {
        install_space_watch_on_main
    } else {
        clear_space_watch_on_main
    };
    if NSThread::is_main_thread() {
        task();
    } else {
        rune_core::main_queue::on_main(task);
    }
}

fn install_space_watch_on_main() {
    if !NSThread::is_main_thread() {
        return;
    }
    if SPACE_WAITER.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        clear_space_watch_on_main();
        return;
    }
    let installed = SPACE_WATCH.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(ref existing) = *guard {
            existing.clear_queued();
            true
        } else {
            *guard = MacActiveSpaceWatch::new(Arc::new(fire_space_waiter));
            guard.is_some()
        }
    });
    // Re-check after installing so a Space switch between query and registration is never missed;
    // also release the waiter if AppKit could not install an observer.
    if !installed || !is_on_inactive_space_on_main() {
        fire_space_waiter();
    }
}

fn clear_space_watch_on_main() {
    if !NSThread::is_main_thread() {
        return;
    }
    if SPACE_WAITER.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return;
    }
    SPACE_WATCH.with(|slot| {
        slot.borrow_mut().take();
    });
}

fn fire_space_waiter() {
    let cb = SPACE_WAITER.lock().unwrap_or_else(|e| e.into_inner()).take();
    rune_core::main_queue::on_main(clear_space_watch_on_main);
    if let Some(cb) = cb {
        cb();
    }
}

fn prepare_on_main() -> Option<HandoverWindow> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let selected = autoreleasepool(|| {
        // SAFETY: `NSThread::is_main_thread()` was verified above.
        let app = unsafe { NSApplication::shared_application() };
        let was_active = app.is_active();
        let candidates = collect_candidates(&app);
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
                && app.is_active()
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
        if win.is_visible() && is_ordinary_window(&win, panel_cls) {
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
            on_active_space: true,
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

    #[test]
    fn ordinary_window_filter_excludes_status_bar_panels_and_children() {
        // Normal top-level window (NSNormalWindowLevel = 0).
        assert!(is_ordinary_window_attrs(false, NORMAL_WINDOW_LEVEL, false));
        // Menu bar status-item window (NSStatusWindowLevel = 25), floating (3), pop-up menu (101).
        assert!(!is_ordinary_window_attrs(false, 25, false));
        assert!(!is_ordinary_window_attrs(false, 3, false));
        assert!(!is_ordinary_window_attrs(false, 101, false));
        assert!(!is_ordinary_window_attrs(false, -1, false));
        // Panels and attached child windows.
        assert!(!is_ordinary_window_attrs(true, NORMAL_WINDOW_LEVEL, false));
        assert!(!is_ordinary_window_attrs(false, NORMAL_WINDOW_LEVEL, true));
    }

    #[test]
    fn first_present_focus_defers_to_handover_promotion() {
        assert!(!first_present_focus(true, true));
        assert!(!first_present_focus(false, true));
        assert!(first_present_focus(true, false));
        assert!(!first_present_focus(false, false));
    }

    #[test]
    fn inactive_space_check_matches_only_single_eligible_off_space_window() {
        assert!(!is_handover_candidate_on_inactive_space(&[]));
        assert!(!is_handover_candidate_on_inactive_space(&[normal(1)]));

        let mut off = normal(1);
        off.on_active_space = false;
        assert!(is_handover_candidate_on_inactive_space(&[off]));
        // Immediate policy still selects the off-Space window rather than falling back to restart.
        assert_eq!(
            select_handover_window(&[off], false).map(|w| w.window_number),
            Some(1)
        );

        // Multi-window, fullscreen, minimized, and invalid windows fall back to standard restart
        // rather than waiting on a Space switch.
        assert!(!is_handover_candidate_on_inactive_space(&[off, normal(2)]));
        let mut fs = off;
        fs.fullscreen = true;
        assert!(!is_handover_candidate_on_inactive_space(&[fs]));
        let mut mini = off;
        mini.miniaturized = true;
        assert!(!is_handover_candidate_on_inactive_space(&[mini]));
        let mut bad = off;
        bad.window_number = 0;
        assert!(!is_handover_candidate_on_inactive_space(&[bad]));
    }
}

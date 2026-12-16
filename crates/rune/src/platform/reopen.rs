//! Reopening a running app: on macOS, a click on its Dock icon, or opening it again from Finder,
//! Spotlight or `open` while it runs. Without this an app whose windows Rune hid (⌘W with
//! `keep_running`, `hide`) stays invisible, because AppKit only brings back minimized windows.
//!
//! AppKit answers the reopen Apple event itself and asks the app delegate
//! `applicationShouldHandleReopen:hasVisibleWindows:`. winit's delegate doesn't implement it,
//! so Rune adds the method to the delegate's class once (`install`). The method only sends an
//! event to the loop; `App::on_reopen` hooks and the default (`target`) run from it, like any
//! other wake, never inside the AppKit callback.

#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::sync::atomic::{AtomicU64, Ordering};

/// One window as reopening sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Candidate {
    /// An app window that still exists and can come back: not a launcher or other
    /// nonactivating panel, an overlay, or a window that closed for good.
    pub reopenable: bool,
    /// On screen and not minimized.
    pub visible: bool,
    pub minimized: bool,
    /// When Rune last hid it (a close with `keep_running`, `hide`), as `stamp` counted.
    pub hidden_at: Option<u64>,
    /// A window of the app itself, not one `App::window` added.
    pub main: bool,
}

/// Whether any window reopening could bring back already shows.
pub(crate) fn has_visible(windows: &[Candidate]) -> bool {
    windows.iter().any(|w| w.reopenable && w.visible)
}

/// The window the default reopen shows, when none shows: a minimized one, as AppKit restores
/// them; else the one Rune hid last; else the first main window, which may never have shown.
pub(crate) fn target(windows: &[Candidate]) -> Option<usize> {
    if has_visible(windows) { return None; }
    let ok = |w: &&Candidate| w.reopenable;
    let indexed = || windows.iter().enumerate().filter(|(_, w)| ok(w));
    indexed().find(|(_, w)| w.minimized).map(|(i, _)| i)
        .or_else(|| indexed().filter_map(|(i, w)| Some((w.hidden_at?, i))).max().map(|(_, i)| i))
        .or_else(|| indexed().find(|(_, w)| w.main).map(|(i, _)| i))
}

static HIDES: AtomicU64 = AtomicU64::new(0);

/// A number larger than every earlier one, for the order windows hid in.
pub(crate) fn stamp() -> u64 { HIDES.fetch_add(1, Ordering::Relaxed) + 1 }

/// What the reopen method answers AppKit: whether AppKit should run its own reopen handling.
/// When AppKit sees a visible window its handling changes nothing, and the activation that
/// came with the reopen already brought the app forward, to the window's Space; so it goes
/// ahead. Otherwise Rune brings the window back itself, unless the event never reached Rune's
/// loop (it has exited), when AppKit still restores what it can.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn appkit_handles(sent: bool, appkit_sees_visible: bool) -> bool { !sent || appkit_sees_visible }

#[cfg(target_os = "macos")]
pub(crate) use mac::{accessory, front, install, unhide};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy, NSWindow};
    use rune_objc::foundation::NSThread;

    /// Calls `reopen` on the main thread each time the app is reopened; it returns whether the
    /// event reached Rune's loop. Wired natively through `RuneApplicationDelegate`.
    pub(crate) fn install(reopen: impl Fn() -> bool + 'static) {
        let _ = winit::platform::macos::set_reopen_handler(Some(Box::new(move |visible| {
            let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&reopen))
                .unwrap_or_else(|_| {
                    eprintln!("rune: reopen callback panicked");
                    false
                });
            super::appkit_handles(sent, visible)
        })));
    }

    /// The app has no Dock icon now (`App::accessory`, `AppHandle::set_dock_icon(false)`).
    pub(crate) fn accessory() -> bool {
        if !NSThread::is_main_thread() { return false; }
        // SAFETY: verified main thread above.
        unsafe { NSApplication::shared_application() }.activation_policy()
            != NSApplicationActivationPolicy::Regular
    }

    /// Unhides the app if it is hidden (⌘H, Hide Others), which also activates it.
    pub(crate) fn unhide() {
        if !NSThread::is_main_thread() { return; }
        // SAFETY: verified main thread above.
        let app = unsafe { NSApplication::shared_application() };
        if app.is_hidden() { app.unhide(None); }
    }

    /// Activates the app with `window` key and in front. Unlike winit's `focus_window`, this
    /// also works while the window is still deminiaturizing.
    pub(crate) fn front(window: &winit::window::Window) {
        if !NSThread::is_main_thread() { return; }
        // SAFETY: verified main thread above.
        unsafe { NSApplication::shared_application() }.activate_ignoring_other_apps(true);
        // TODO(rune-objc): use `platform::macos::ns_window` directly once it migrates off `objc2`.
        if let Some(window) = crate::platform::macos::ns_window(window) {
            let ptr = std::ptr::from_ref(&*window).cast::<NSWindow>();
            // SAFETY: `window` is a live `NSWindow` kept alive across this borrow on the main thread.
            unsafe { &*ptr }.make_key_and_order_front(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(visible: bool, hidden_at: Option<u64>) -> Candidate {
        Candidate { reopenable: true, visible, minimized: false, hidden_at, main: false }
    }

    #[test]
    fn reopening_shows_the_window_hidden_last() {
        let windows = [Candidate { main: true, ..window(false, Some(1)) }, window(false, Some(3)), window(false, Some(2))];
        assert!(!has_visible(&windows));
        assert_eq!(target(&windows), Some(1));
    }

    #[test]
    fn a_visible_window_leaves_reopening_alone() {
        let windows = [window(true, None), window(false, Some(5))];
        assert!(has_visible(&windows));
        assert_eq!(target(&windows), None);
    }

    #[test]
    fn a_minimized_window_comes_back_first() {
        let windows = [window(false, Some(9)), Candidate { minimized: true, ..window(false, None) }];
        assert_eq!(target(&windows), Some(1));
    }

    #[test]
    fn without_a_hidden_window_the_main_window_shows() {
        let windows = [window(false, None), Candidate { main: true, ..window(false, None) }];
        assert_eq!(target(&windows), Some(1));
    }

    #[test]
    fn panels_and_closed_windows_never_come_back_or_count_as_visible() {
        let panel = Candidate { reopenable: false, ..window(true, Some(7)) };
        let closed = Candidate { reopenable: false, main: true, ..window(false, Some(8)) };
        assert!(!has_visible(&[panel, closed]));
        assert_eq!(target(&[panel, closed]), None);
        assert_eq!(target(&[panel, closed, window(false, Some(1))]), Some(2));
    }

    #[test]
    fn appkit_handles_a_reopen_unless_rune_brings_a_window_back() {
        assert!(appkit_handles(true, true), "a window shows: AppKit's handling, which changes nothing");
        assert!(!appkit_handles(true, false), "none shows: Rune's");
        assert!(appkit_handles(false, false), "the loop is gone: AppKit's");
    }

    #[test]
    fn stamps_count_up() {
        let (a, b) = (stamp(), stamp());
        assert!(b > a);
    }
}

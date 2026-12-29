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
#[doc(hidden)] pub struct Candidate {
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
#[doc(hidden)] pub fn has_visible(windows: &[Candidate]) -> bool {
    windows.iter().any(|w| w.reopenable && w.visible)
}

/// The window the default reopen shows, when none shows: a minimized one, as AppKit restores
/// them; else the one Rune hid last; else the first main window, which may never have shown.
#[doc(hidden)] pub fn target(windows: &[Candidate]) -> Option<usize> {
    target_after_hooks(&[], windows)
}

/// Like [`target`], after `App::on_reopen` hooks and their pending window requests have run.
///
/// A window that was visible or minimized in `before` and is neither in `after` was closed or
/// hidden by a hook (for example a `keep_running` window dismissed via `WindowHandle::close` or
/// `WindowHandle::hide`), so the default skips it instead of immediately bringing it back as the
/// most recently hidden window.
#[doc(hidden)] pub fn target_after_hooks(before: &[Candidate], after: &[Candidate]) -> Option<usize> {
    if has_visible(after) { return None; }
    let eligible = |&(i, w): &(usize, &Candidate)| {
        if !w.reopenable { return false; }
        let dismissed = before.get(i).is_some_and(|b| b.visible || b.minimized)
            && !w.visible
            && !w.minimized;
        !dismissed
    };
    let indexed = || after.iter().enumerate().filter(eligible);
    indexed().find(|(_, w)| w.minimized).map(|(i, _)| i)
        .or_else(|| indexed().filter_map(|(i, w)| Some((w.hidden_at?, i))).max().map(|(_, i)| i))
        .or_else(|| indexed().find(|(_, w)| w.main).map(|(i, _)| i))
}

/// The already-visible window to raise when a reopen arrives while a window shows: prefers the
/// most recently focused (`focus_order`) reopenable visible window on the active Space, then any
/// reopenable visible window on the active Space, then falls back to the same order across all
/// Spaces so a window on another Space still comes forward.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn visible_target(
    windows: &[Candidate],
    focus_order: &[usize],
    mut on_active_space: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let is_visible = |i: usize| windows.get(i).is_some_and(|w| w.reopenable && w.visible);
    let ordered = focus_order
        .iter()
        .copied()
        .chain((0..windows.len()).filter(|i| !focus_order.contains(i)));
    let mut fallback = None;
    for i in ordered {
        if !is_visible(i) { continue; }
        if fallback.is_none() { fallback = Some(i); }
        if on_active_space(i) { return Some(i); }
    }
    fallback
}

/// Whether `applicationShouldHandleReopen:hasVisibleWindows:` should synchronously request app
/// activation while the Dock click's cooperative-activation context is active.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn should_activate_on_reopen(accessory: bool, quitting: bool) -> bool {
    !accessory && !quitting
}

static HIDES: AtomicU64 = AtomicU64::new(0);

/// A number larger than every earlier one, for the order windows hid in.
#[doc(hidden)] pub fn stamp() -> u64 { HIDES.fetch_add(1, Ordering::Relaxed) + 1 }

/// What the reopen method answers AppKit: whether AppKit should run its own reopen handling.
/// When AppKit sees a visible window its handling goes ahead while Rune also activates and raises
/// the frontmost visible window. Otherwise Rune brings the window back itself, unless the event
/// never reached Rune's loop (it has exited), when AppKit still restores what it can.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn appkit_handles(sent: bool, appkit_sees_visible: bool) -> bool { !sent || appkit_sees_visible }

#[cfg(target_os = "macos")]
static LAST_APP_HIDE_ORDER: AtomicU64 = AtomicU64::new(0);

/// Whether a finishing window host or overlay should dispatch a pending whole-app hide/unhide
/// request: true when the app keeps running (`!exiting && !pending_quit`), false on quit/exit.
#[inline]
#[doc(hidden)] pub const fn should_apply_app_hide_on_finish(exiting: bool, pending_quit: bool) -> bool {
    !exiting && !pending_quit
}

#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(test, feature = "test-hooks")))]
thread_local! {
    static APP_HIDE_OBSERVER: std::cell::RefCell<Option<Vec<(std::num::NonZeroU64, crate::AppHideRequest)>>> =
        const { std::cell::RefCell::new(None) };
}

/// Captures whole-app hide/unhide dispatches on the current thread instead of invoking AppKit.
#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(test, feature = "test-hooks")))]
#[doc(hidden)] pub fn record_app_hide_for_test<R>(
    f: impl FnOnce() -> R,
) -> (R, Vec<(std::num::NonZeroU64, crate::AppHideRequest)>) {
    struct Restore(Option<Vec<(std::num::NonZeroU64, crate::AppHideRequest)>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            APP_HIDE_OBSERVER.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let prev = APP_HIDE_OBSERVER.with(|cell| cell.borrow_mut().replace(Vec::new()));
    let guard = Restore(prev);
    let out = f();
    let recorded = APP_HIDE_OBSERVER.with(|cell| cell.borrow_mut().take()).unwrap_or_default();
    drop(guard);
    (out, recorded)
}

/// Dispatches an already-taken whole-app hide/unhide request to the active test observer or
/// (on macOS) AppKit.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn dispatch_app_hide_ordered(
    order: std::num::NonZeroU64,
    req: crate::AppHideRequest,
) {
    #[cfg(any(test, feature = "test-hooks"))]
    if APP_HIDE_OBSERVER.with(|cell| {
        if let Some(log) = cell.borrow_mut().as_mut() {
            log.push((order, req));
            true
        } else {
            false
        }
    }) {
        return;
    }
    #[cfg(target_os = "macos")]
    apply_app_hide(order, req);
    #[cfg(not(target_os = "macos"))]
    let _ = (order, req);
}

/// Consumes any latched whole-app hide/unhide request on `rt` and dispatches it when
/// `should_apply_app_hide_on_finish(exiting, pending_quit)` holds.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn dispatch_app_hide_with_flags(
    rt: &mut crate::runtime::RuntimeCore,
    exiting: bool,
    pending_quit: bool,
    before_apply: impl FnOnce(),
) -> bool {
    let Some((order, req)) = rt.host.take_app_hide_ordered() else {
        return false;
    };
    if !should_apply_app_hide_on_finish(exiting, pending_quit) {
        return false;
    }
    before_apply();
    dispatch_app_hide_ordered(order, req);
    true
}

/// Consumes any latched whole-app hide/unhide request on `rt` and dispatches it unless the app is
/// exiting or has a pending quit.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn dispatch_app_hide(
    rt: &mut crate::runtime::RuntimeCore,
    exiting: bool,
) -> bool {
    dispatch_app_hide_with_flags(rt, exiting, crate::quit::cleanup::has_pending_quit(), || {})
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use mac::{
    accessory, activate, apply_app_hide, front, hide, install, is_hidden, is_on_active_space, unhide,
};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy};
    use rune_objc::foundation::NSThread;

    /// Calls `reopen` on the main thread each time the app is reopened; it returns whether the
    /// event reached Rune's loop. Wired natively through `RuneApplicationDelegate`.
    #[doc(hidden)] pub fn install(reopen: impl Fn() -> bool + 'static) {
        let _ = winit::platform::macos::set_reopen_handler(Some(Box::new(move |visible| {
            let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&reopen))
                .unwrap_or_else(|_| {
                    eprintln!("rune: reopen callback panicked");
                    false
                });
            // Request activation synchronously inside `applicationShouldHandleReopen:` while
            // the Dock's reopen Apple event still carries macOS 14+ cooperative activation.
            if sent
                && super::should_activate_on_reopen(
                    accessory(),
                    crate::quit::quitting() || crate::quit::cleanup::has_pending_quit(),
                )
            {
                activate();
            }
            super::appkit_handles(sent, visible)
        })));
    }

    /// Activates the app using `-[NSApplication activate]` (macOS 14+), falling back to
    /// `activateIgnoringOtherApps:` on older macOS releases.
    #[doc(hidden)] pub fn activate() {
        if !NSThread::is_main_thread() { return; }
        // SAFETY: verified main thread above.
        unsafe { NSApplication::shared_application() }.activate();
    }

    /// Whether `window` sits on the currently active macOS Space.
    #[doc(hidden)] pub fn is_on_active_space(window: &winit::window::Window) -> bool {
        if !NSThread::is_main_thread() { return false; }
        crate::platform::macos::ns_window(window).is_some_and(|w| w.is_on_active_space())
    }

    /// The app has no Dock icon now (`App::accessory`, `AppHandle::set_dock_icon(false)`).
    #[doc(hidden)] pub fn accessory() -> bool {
        if !NSThread::is_main_thread() { return false; }
        // SAFETY: verified main thread above.
        unsafe { NSApplication::shared_application() }.activation_policy()
            != NSApplicationActivationPolicy::Regular
    }

    /// Whether the entire app is currently hidden (`[NSApp isHidden]`, e.g. Command-H or `Tx::hide_app`).
    #[doc(hidden)] pub fn is_hidden() -> bool {
        if !NSThread::is_main_thread() { return false; }
        // SAFETY: verified main thread above.
        unsafe { NSApplication::shared_application() }.is_hidden()
    }

    /// Hides the entire app (`[NSApp hide:nil]`), matching Command-H: orders out every window
    /// and resigns active status; clicking the Dock icon or calling [`unhide`] restores it.
    #[doc(hidden)] pub fn hide() {
        if !NSThread::is_main_thread() { return; }
        // SAFETY: verified main thread above.
        let app = unsafe { NSApplication::shared_application() };
        if !app.is_hidden() { app.hide(None); }
    }

    /// Unhides the app if it is hidden (⌘H, Hide Others), which also activates it.
    #[doc(hidden)] pub fn unhide() {
        if !NSThread::is_main_thread() { return; }
        // SAFETY: verified main thread above.
        let app = unsafe { NSApplication::shared_application() };
        if app.is_hidden() { app.unhide(None); }
    }

    /// Applies a whole-app hide/unhide request on the main thread when `order` is strictly newer
    /// than any request already applied, so an older host's drain cannot undo a newer one.
    #[doc(hidden)] pub fn apply_app_hide(order: std::num::NonZeroU64, req: crate::AppHideRequest) {
        if !NSThread::is_main_thread() { return; }
        let stamp = order.get();
        if super::LAST_APP_HIDE_ORDER.fetch_max(stamp, super::Ordering::AcqRel) >= stamp { return; }
        match req {
            crate::AppHideRequest::Hide => hide(),
            crate::AppHideRequest::Unhide => unhide(),
        }
    }

    /// Activates the app with `window` key and in front. Unlike winit's `focus_window`, this
    /// also works while the window is still deminiaturizing.
    #[doc(hidden)] pub fn front(window: &winit::window::Window) {
        if !NSThread::is_main_thread() { return; }
        activate();
        if let Some(window) = crate::platform::macos::ns_window(window) {
            window.make_key_and_order_front(None);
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
    fn visible_target_prefers_most_recently_focused_on_active_space() {
        let windows = [window(true, None), window(true, None), window(true, None)];
        // Both on the active Space: most recently focused wins.
        assert_eq!(visible_target(&windows, &[2, 0, 1], |_| true), Some(2));
        // Slot 2 was focused last on another Space; slot 1 is on the active Space.
        assert_eq!(visible_target(&windows, &[2, 1, 0], |i| i == 1), Some(1));
        // Unlisted active-Space window still beats a listed window on another Space.
        assert_eq!(visible_target(&windows, &[0], |i| i == 2), Some(2));
    }

    #[test]
    fn visible_target_falls_back_across_spaces_and_skips_ineligible_windows() {
        let panel = Candidate { reopenable: false, ..window(true, None) };
        let minimized = Candidate { minimized: true, ..window(false, None) };
        let hidden = window(false, Some(4));
        assert_eq!(visible_target(&[panel, minimized, hidden], &[0, 1, 2], |_| true), None);

        let windows = [panel, hidden, window(true, None), window(true, None)];
        // Stale out-of-bounds, panel, and hidden slots are skipped; when no window is on the
        // active Space, the most recently focused visible window still comes forward.
        assert_eq!(visible_target(&windows, &[99, 0, 1, 3, 2], |_| false), Some(3));
        // Empty focus order falls back to the first visible reopenable slot.
        assert_eq!(visible_target(&windows, &[], |_| false), Some(2));
    }

    #[test]
    fn should_activate_on_reopen_skips_accessory_and_quitting() {
        assert!(should_activate_on_reopen(false, false));
        assert!(!should_activate_on_reopen(true, false));
        assert!(!should_activate_on_reopen(false, true));
        assert!(!should_activate_on_reopen(true, true));
    }

    #[test]
    fn target_after_hooks_skips_windows_closed_or_hidden_by_hook() {
        let main_hidden = Candidate { main: true, ..window(false, Some(1)) };
        let extra_open = window(true, None);
        let before = [main_hidden, extra_open];

        // Ephemeral extra window closed for good: main comes back.
        let extra_gone = Candidate { reopenable: false, ..window(false, None) };
        assert_eq!(target_after_hooks(&before, &[main_hidden, extra_gone]), Some(0));

        // keep_running extra window closed or hidden in on_reopen gets a newer stamp, yet must
        // not bounce straight back open ahead of main.
        let extra_just_hidden = window(false, Some(2));
        assert_eq!(target_after_hooks(&before, &[main_hidden, extra_just_hidden]), Some(0));

        // Closing the only window inside on_reopen leaves nothing to reopen.
        let main_open = Candidate { main: true, ..window(true, None) };
        assert_eq!(target_after_hooks(&[main_open], &[main_hidden]), None);

        // Minimized window dismissed by a hook is also skipped; an untouched one still returns.
        let extra_min = Candidate { minimized: true, ..window(false, None) };
        assert_eq!(target_after_hooks(&[main_hidden, extra_min], &[main_hidden, extra_just_hidden]), Some(0));
        assert_eq!(target_after_hooks(&[main_hidden, extra_min], &[main_hidden, extra_min]), Some(1));

        // Another window still visible (or reopened by the hook) skips the default.
        assert_eq!(target_after_hooks(&before, &[main_hidden, extra_open]), None);
        // A newly added slot beyond `before` is not treated as dismissed.
        assert_eq!(target_after_hooks(&[extra_open], &[extra_just_hidden, main_hidden]), Some(1));
    }

    #[test]
    fn stamps_count_up() {
        let (a, b) = (stamp(), stamp());
        assert!(b > a);
    }
}

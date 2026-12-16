//! AppKit native window tabbing (`NSWindow.tabbingIdentifier`, `NSWindow.tabbingMode`, and
//! `NSWindowTabGroup` actions: `addTabbedWindow:ordered:`, `mergeAllWindows:`, `toggleTabBar:`).

use rune_objc::app_kit::{
    NSWindow, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use rune_objc::foundation::NSThread;
use rune_objc::{
    AnyObject, BOOL, NSString, Retained, autoreleasepool, class, from_objc_bool, msg_send,
};

use crate::MacTabbingMode;
use crate::window::spec::{TabbingEligibility, can_add_tabbed_window};

#[cfg(test)]
#[path = "tabbing_tests.rs"]
mod tests;

const _: () = {
    assert!(NSWindowTabbingMode::Automatic.0 == MacTabbingMode::Automatic.to_raw());
    assert!(NSWindowTabbingMode::Preferred.0 == MacTabbingMode::Preferred.to_raw());
    assert!(NSWindowTabbingMode::Disallowed.0 == MacTabbingMode::Disallowed.to_raw());
};

/// Maps Rune's [`MacTabbingMode`] onto AppKit's `NSWindowTabbingMode`.
pub(super) const fn to_ns_tabbing_mode(mode: MacTabbingMode) -> NSWindowTabbingMode {
    match mode {
        MacTabbingMode::Automatic => NSWindowTabbingMode::Automatic,
        MacTabbingMode::Preferred => NSWindowTabbingMode::Preferred,
        MacTabbingMode::Disallowed => NSWindowTabbingMode::Disallowed,
    }
}

/// Maps AppKit's `NSWindowTabbingMode` back to [`MacTabbingMode`].
pub(super) const fn from_ns_tabbing_mode(mode: NSWindowTabbingMode) -> Option<MacTabbingMode> {
    MacTabbingMode::from_raw(mode.0)
}

/// Small seam over `NSWindow` so unit tests verify tabbing option application, mode mapping, and
/// action guards without requiring a live WindowServer connection on the main thread.
pub(super) trait TabbingTarget {
    fn is_panel(&self) -> bool;
    fn is_titled(&self) -> bool;
    fn tabbing_mode(&self) -> NSWindowTabbingMode;
    fn set_tabbing_mode(&self, mode: NSWindowTabbingMode);
    fn tabbing_identifier(&self) -> String;
    fn set_tabbing_identifier(&self, identifier: &NSString);
    fn add_tabbed_window_above(&self, other: &Self);
    fn merge_all_windows(&self);
    fn toggle_tab_bar(&self);
}

#[allow(unsafe_code)]
impl TabbingTarget for NSWindow {
    fn is_panel(&self) -> bool {
        // SAFETY: `self` is a live `NSWindow`; `isKindOfClass:` returns `BOOL`.
        let ok: BOOL = unsafe { msg_send![self, isKindOfClass: class!(NSPanel)] };
        from_objc_bool(ok)
    }

    fn is_titled(&self) -> bool {
        self.style_mask().contains(NSWindowStyleMask::Titled)
    }

    fn tabbing_mode(&self) -> NSWindowTabbingMode {
        // SAFETY: `self` is a live `NSWindow`; `tabbingMode` returns `NSWindowTabbingMode`.
        unsafe { msg_send![self, tabbingMode] }
    }

    fn set_tabbing_mode(&self, mode: NSWindowTabbingMode) {
        self.set_tabbing_mode(mode);
    }

    fn tabbing_identifier(&self) -> String {
        autoreleasepool(|| {
            // SAFETY: `self` is a live `NSWindow`; `tabbingIdentifier` returns an `NSString *`.
            let raw: *const AnyObject = unsafe { msg_send![self, tabbingIdentifier] };
            if raw.is_null() {
                String::new()
            } else {
                // SAFETY: `raw` is a non-null `NSString *` kept alive by the autorelease pool.
                unsafe { NSString::read_ptr(raw) }
            }
        })
    }

    fn set_tabbing_identifier(&self, identifier: &NSString) {
        self.set_tabbing_identifier(identifier);
    }

    fn add_tabbed_window_above(&self, other: &Self) {
        // SAFETY: Both `self` and `other` are live `NSWindow`s on the main thread.
        unsafe {
            let _: () = msg_send![
                self,
                addTabbedWindow: other.as_ptr(),
                ordered: NSWindowOrderingMode::Above
            ];
        }
    }

    fn merge_all_windows(&self) {
        // SAFETY: `self` is a live `NSWindow` on the main thread; `sender` is nullable.
        unsafe {
            let _: () = msg_send![self, mergeAllWindows: std::ptr::null::<AnyObject>()];
        }
    }

    fn toggle_tab_bar(&self) {
        // SAFETY: `self` is a live `NSWindow` on the main thread; `sender` is nullable.
        unsafe {
            let _: () = msg_send![self, toggleTabBar: std::ptr::null::<AnyObject>()];
        }
    }
}

fn eligibility(target: &impl TabbingTarget) -> TabbingEligibility {
    TabbingEligibility {
        is_panel: target.is_panel(),
        is_titled: target.is_titled(),
        mode: from_ns_tabbing_mode(target.tabbing_mode()),
    }
}

pub(super) fn apply_options_to(
    target: &impl TabbingTarget,
    identifier: Option<&str>,
    mode: Option<MacTabbingMode>,
) {
    if target.is_panel() {
        return;
    }
    if let Some(id) = identifier {
        target.set_tabbing_identifier(&NSString::from_str(id));
    }
    if let Some(mode) = mode {
        target.set_tabbing_mode(to_ns_tabbing_mode(mode));
    }
}

pub(super) fn read_identifier_from(target: &impl TabbingTarget) -> Option<String> {
    if target.is_panel() {
        return None;
    }
    Some(target.tabbing_identifier())
}

pub(super) fn read_mode_from(target: &impl TabbingTarget) -> Option<MacTabbingMode> {
    if target.is_panel() {
        return None;
    }
    from_ns_tabbing_mode(target.tabbing_mode())
}

pub(super) fn add_tabbed_window_to<T: TabbingTarget>(
    host: &T,
    other: &T,
    same_window: bool,
) -> bool {
    if !can_add_tabbed_window(same_window, eligibility(host), eligibility(other)) {
        return false;
    }
    host.add_tabbed_window_above(other);
    true
}

pub(super) fn merge_all_windows_on(target: &impl TabbingTarget) -> bool {
    if !eligibility(target).allows_action() {
        return false;
    }
    target.merge_all_windows();
    true
}

pub(super) fn toggle_tab_bar_on(target: &impl TabbingTarget) -> bool {
    if !eligibility(target).allows_action() {
        return false;
    }
    target.toggle_tab_bar();
    true
}

/// Applies configured `tabbingIdentifier` and `tabbingMode` to an ordinary macOS `NSWindow`.
/// Adopted `NSPanel`s are ignored.
// TODO(rune-objc): Take `&rune_objc::app_kit::NSWindow` once `platform/macos.rs` migrates.
#[allow(unsafe_code)]
pub(crate) fn apply_options(
    window: &objc2_app_kit::NSWindow,
    options: &crate::MacWindowOptions,
) {
    // SAFETY: Both `NSWindow` types are align-1 zero-sized opaque wrappers around `NSWindow *`.
    let window = unsafe { &*std::ptr::from_ref(window).cast::<NSWindow>() };
    apply_options_to(window, options.tabbing_identifier.as_deref(), options.tabbing_mode);
}

/// Reads `NSWindow.tabbingIdentifier` on the main thread for an ordinary macOS window.
pub(crate) fn tabbing_identifier(window: &winit::window::Window) -> Option<String> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = super::geometry::rune_ns_window(window)?;
    read_identifier_from(&*ns)
}

/// Reads `NSWindow.tabbingMode` on the main thread for an ordinary macOS window.
pub(crate) fn tabbing_mode(window: &winit::window::Window) -> Option<MacTabbingMode> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = super::geometry::rune_ns_window(window)?;
    read_mode_from(&*ns)
}

/// Adds `other` as a native macOS tab above `host` (`-[NSWindow addTabbedWindow:ordered:]`).
pub(crate) fn add_tabbed_window(
    host: &winit::window::Window,
    other: &winit::window::Window,
) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let (Some(host_ns), Some(other_ns)) =
        (super::geometry::rune_ns_window(host), super::geometry::rune_ns_window(other))
    else {
        return false;
    };
    let same = std::ptr::eq(Retained::as_ptr(&host_ns), Retained::as_ptr(&other_ns));
    add_tabbed_window_to(&*host_ns, &*other_ns, same)
}

/// Merges all open windows sharing `window`'s `tabbingIdentifier` into one tab group
/// (`-[NSWindow mergeAllWindows:]`).
pub(crate) fn merge_all_windows(window: &winit::window::Window) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(ns) = super::geometry::rune_ns_window(window) else { return false };
    merge_all_windows_on(&*ns)
}

/// Shows or hides the native macOS tab bar for `window` (`-[NSWindow toggleTabBar:]`).
pub(crate) fn toggle_tab_bar(window: &winit::window::Window) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(ns) = super::geometry::rune_ns_window(window) else { return false };
    toggle_tab_bar_on(&*ns)
}

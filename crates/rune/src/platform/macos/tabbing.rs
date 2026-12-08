//! AppKit native window tabbing (`NSWindow.tabbingIdentifier`, `NSWindow.tabbingMode`, and
//! `NSWindowTabGroup` actions: `addTabbedWindow:ordered:`, `mergeAllWindows:`, `toggleTabBar:`).

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSWindow, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode};
use objc2_foundation::NSString;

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

impl TabbingTarget for NSWindow {
    fn is_panel(&self) -> bool {
        super::is_panel_object(self)
    }

    fn is_titled(&self) -> bool {
        self.styleMask().contains(NSWindowStyleMask::Titled)
    }

    fn tabbing_mode(&self) -> NSWindowTabbingMode {
        self.tabbingMode()
    }

    fn set_tabbing_mode(&self, mode: NSWindowTabbingMode) {
        self.setTabbingMode(mode);
    }

    fn tabbing_identifier(&self) -> String {
        self.tabbingIdentifier().to_string()
    }

    fn set_tabbing_identifier(&self, identifier: &NSString) {
        self.setTabbingIdentifier(identifier);
    }

    fn add_tabbed_window_above(&self, other: &Self) {
        self.addTabbedWindow_ordered(other, NSWindowOrderingMode::Above);
    }

    fn merge_all_windows(&self) {
        self.mergeAllWindows(None);
    }

    fn toggle_tab_bar(&self) {
        self.toggleTabBar(None);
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
pub(crate) fn apply_options(window: &NSWindow, options: &crate::MacWindowOptions) {
    apply_options_to(window, options.tabbing_identifier.as_deref(), options.tabbing_mode);
}

/// Reads `NSWindow.tabbingIdentifier` on the main thread for an ordinary macOS window.
pub(crate) fn tabbing_identifier(window: &winit::window::Window) -> Option<String> {
    let _mtm = MainThreadMarker::new()?;
    let ns = super::ns_window(window)?;
    read_identifier_from(&*ns)
}

/// Reads `NSWindow.tabbingMode` on the main thread for an ordinary macOS window.
pub(crate) fn tabbing_mode(window: &winit::window::Window) -> Option<MacTabbingMode> {
    let _mtm = MainThreadMarker::new()?;
    let ns = super::ns_window(window)?;
    read_mode_from(&*ns)
}

/// Adds `other` as a native macOS tab above `host` (`-[NSWindow addTabbedWindow:ordered:]`).
pub(crate) fn add_tabbed_window(
    host: &winit::window::Window,
    other: &winit::window::Window,
) -> bool {
    let Some(_mtm) = MainThreadMarker::new() else { return false };
    let (Some(host_ns), Some(other_ns)) = (super::ns_window(host), super::ns_window(other)) else {
        return false;
    };
    let same = std::ptr::eq(Retained::as_ptr(&host_ns), Retained::as_ptr(&other_ns));
    add_tabbed_window_to(&*host_ns, &*other_ns, same)
}

/// Merges all open windows sharing `window`'s `tabbingIdentifier` into one tab group
/// (`-[NSWindow mergeAllWindows:]`).
pub(crate) fn merge_all_windows(window: &winit::window::Window) -> bool {
    let Some(_mtm) = MainThreadMarker::new() else { return false };
    let Some(ns) = super::ns_window(window) else { return false };
    merge_all_windows_on(&*ns)
}

/// Shows or hides the native macOS tab bar for `window` (`-[NSWindow toggleTabBar:]`).
pub(crate) fn toggle_tab_bar(window: &winit::window::Window) -> bool {
    let Some(_mtm) = MainThreadMarker::new() else { return false };
    let Some(ns) = super::ns_window(window) else { return false };
    toggle_tab_bar_on(&*ns)
}

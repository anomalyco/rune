use std::cell::{Cell, RefCell};

use super::*;

struct FakeWindow {
    id: &'static str,
    panel: bool,
    titled: bool,
    mode: Cell<NSWindowTabbingMode>,
    mode_calls: Cell<usize>,
    identifier: RefCell<String>,
    identifier_calls: Cell<usize>,
    added_tabs: RefCell<Vec<&'static str>>,
    merge_calls: Cell<usize>,
    toggle_bar_calls: Cell<usize>,
}

impl FakeWindow {
    fn ordinary(id: &'static str) -> Self {
        Self {
            id,
            panel: false,
            titled: true,
            mode: Cell::new(NSWindowTabbingMode::Automatic),
            mode_calls: Cell::new(0),
            identifier: RefCell::new("WinitWindow".into()),
            identifier_calls: Cell::new(0),
            added_tabs: RefCell::new(Vec::new()),
            merge_calls: Cell::new(0),
            toggle_bar_calls: Cell::new(0),
        }
    }

    fn borderless(id: &'static str) -> Self {
        Self { titled: false, ..Self::ordinary(id) }
    }

    fn panel(id: &'static str) -> Self {
        Self { panel: true, ..Self::ordinary(id) }
    }

    fn with_mode(self, mode: NSWindowTabbingMode) -> Self {
        self.mode.set(mode);
        self
    }
}

impl TabbingTarget for FakeWindow {
    fn is_panel(&self) -> bool { self.panel }
    fn is_titled(&self) -> bool { self.titled }
    fn tabbing_mode(&self) -> NSWindowTabbingMode { self.mode.get() }
    fn set_tabbing_mode(&self, mode: NSWindowTabbingMode) {
        self.mode_calls.set(self.mode_calls.get() + 1);
        self.mode.set(mode);
    }
    fn tabbing_identifier(&self) -> String { self.identifier.borrow().clone() }
    fn set_tabbing_identifier(&self, identifier: &NSString) {
        self.identifier_calls.set(self.identifier_calls.get() + 1);
        *self.identifier.borrow_mut() = identifier.to_string();
    }
    fn add_tabbed_window_above(&self, other: &Self) {
        self.added_tabs.borrow_mut().push(other.id);
    }
    fn merge_all_windows(&self) {
        self.merge_calls.set(self.merge_calls.get() + 1);
    }
    fn toggle_tab_bar(&self) {
        self.toggle_bar_calls.set(self.toggle_bar_calls.get() + 1);
    }
}

#[test]
fn tabbing_mode_maps_bijectively_to_appkit_constants() {
    let pairs = [
        (MacTabbingMode::Automatic, NSWindowTabbingMode::Automatic),
        (MacTabbingMode::Preferred, NSWindowTabbingMode::Preferred),
        (MacTabbingMode::Disallowed, NSWindowTabbingMode::Disallowed),
    ];
    for (rune_mode, ns_mode) in pairs {
        assert_eq!(to_ns_tabbing_mode(rune_mode), ns_mode);
        assert_eq!(from_ns_tabbing_mode(ns_mode), Some(rune_mode));
    }
    assert_eq!(from_ns_tabbing_mode(NSWindowTabbingMode(-1)), None);
    assert_eq!(from_ns_tabbing_mode(NSWindowTabbingMode(99)), None);
}

#[test]
fn apply_options_respects_unset_defaults_and_skips_panels() {
    let win = FakeWindow::ordinary("main");
    apply_options_to(&win, None, None);
    assert_eq!(win.identifier_calls.get(), 0);
    assert_eq!(win.mode_calls.get(), 0);
    assert_eq!(win.identifier.borrow().as_str(), "WinitWindow");
    assert_eq!(win.mode.get(), NSWindowTabbingMode::Automatic);

    // Identifier alone must NOT force Preferred mode (unlike winit's with_tabbing_identifier).
    apply_options_to(&win, Some("com.example.docs"), None);
    assert_eq!(win.identifier_calls.get(), 1);
    assert_eq!(win.mode_calls.get(), 0);
    assert_eq!(read_identifier_from(&win).as_deref(), Some("com.example.docs"));
    assert_eq!(read_mode_from(&win), Some(MacTabbingMode::Automatic));

    // Mode alone updates only tabbingMode.
    apply_options_to(&win, None, Some(MacTabbingMode::Preferred));
    assert_eq!(win.identifier_calls.get(), 1);
    assert_eq!(win.mode_calls.get(), 1);
    assert_eq!(read_mode_from(&win), Some(MacTabbingMode::Preferred));

    // Both together apply identifier and mode.
    apply_options_to(&win, Some("com.example.workspace"), Some(MacTabbingMode::Disallowed));
    assert_eq!(win.identifier_calls.get(), 2);
    assert_eq!(win.mode_calls.get(), 2);
    assert_eq!(read_identifier_from(&win).as_deref(), Some("com.example.workspace"));
    assert_eq!(read_mode_from(&win), Some(MacTabbingMode::Disallowed));

    // Adopted panels are untouched and report None for tabbing getters.
    let panel = FakeWindow::panel("launcher");
    apply_options_to(&panel, Some("com.example.docs"), Some(MacTabbingMode::Preferred));
    assert_eq!(panel.identifier_calls.get(), 0);
    assert_eq!(panel.mode_calls.get(), 0);
    assert_eq!(read_identifier_from(&panel), None);
    assert_eq!(read_mode_from(&panel), None);
}

#[test]
fn add_tabbed_window_guards_self_panels_borderless_and_disallowed() {
    let host = FakeWindow::ordinary("host").with_mode(NSWindowTabbingMode::Preferred);
    let child = FakeWindow::ordinary("child").with_mode(NSWindowTabbingMode::Automatic);
    assert!(add_tabbed_window_to(&host, &child, false));
    assert_eq!(host.added_tabs.borrow().as_slice(), &["child"]);

    // Reject self-tabbing.
    assert!(!add_tabbed_window_to(&host, &host, true));
    assert_eq!(host.added_tabs.borrow().len(), 1);

    // Reject panels and borderless windows in either slot.
    let panel = FakeWindow::panel("panel");
    let borderless = FakeWindow::borderless("hud");
    assert!(!add_tabbed_window_to(&panel, &child, false));
    assert!(!add_tabbed_window_to(&host, &panel, false));
    assert!(!add_tabbed_window_to(&borderless, &child, false));
    assert!(!add_tabbed_window_to(&host, &borderless, false));

    // Reject Disallowed windows in either slot.
    let disallowed = FakeWindow::ordinary("inspector").with_mode(NSWindowTabbingMode::Disallowed);
    assert!(!add_tabbed_window_to(&disallowed, &child, false));
    assert!(!add_tabbed_window_to(&host, &disallowed, false));
    assert_eq!(host.added_tabs.borrow().len(), 1);
}

#[test]
fn merge_all_windows_and_toggle_tab_bar_guard_ineligible_windows() {
    let ordinary = FakeWindow::ordinary("doc");
    assert!(merge_all_windows_on(&ordinary));
    assert!(toggle_tab_bar_on(&ordinary));
    assert_eq!(ordinary.merge_calls.get(), 1);
    assert_eq!(ordinary.toggle_bar_calls.get(), 1);

    let preferred = FakeWindow::ordinary("doc2").with_mode(NSWindowTabbingMode::Preferred);
    assert!(merge_all_windows_on(&preferred));
    assert!(toggle_tab_bar_on(&preferred));

    for rejected in [
        FakeWindow::panel("panel"),
        FakeWindow::borderless("hud"),
        FakeWindow::ordinary("utility").with_mode(NSWindowTabbingMode::Disallowed),
    ] {
        assert!(!merge_all_windows_on(&rejected));
        assert!(!toggle_tab_bar_on(&rejected));
        assert_eq!(rejected.merge_calls.get(), 0);
        assert_eq!(rejected.toggle_bar_calls.get(), 0);
    }
}

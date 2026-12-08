//! Native macOS window tabbing queries and actions on [`WindowHandle`]
//! (`NSWindow.tabbingIdentifier`, `NSWindow.tabbingMode`, and `NSWindowTabGroup` operations).

use super::WindowHandle;

#[cfg(test)]
#[path = "tabbing_tests.rs"]
mod tests;

impl WindowHandle {
    /// Returns this window's live native macOS tabbing identifier (`NSWindow.tabbingIdentifier`).
    ///
    /// Returns `None` before native creation, after closing, for non-activating panels, off the UI
    /// thread, and on non-macOS, headless, or web runs. Call on the UI thread.
    pub fn tabbing_identifier(&self) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            let window = self.window().ok()?;
            crate::platform::macos::tabbing::tabbing_identifier(&window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Returns this window's live native macOS tabbing mode (`NSWindow.tabbingMode`).
    ///
    /// Returns `None` before native creation, after closing, for non-activating panels, for
    /// unrecognized AppKit modes, off the UI thread, and on non-macOS, headless, or web runs. Call
    /// on the UI thread.
    pub fn tabbing_mode(&self) -> Option<crate::MacTabbingMode> {
        #[cfg(target_os = "macos")]
        {
            let window = self.window().ok()?;
            crate::platform::macos::tabbing::tabbing_mode(&window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Adds `other` as a tab next to this window in its native macOS `NSWindowTabGroup`
    /// (`-[NSWindow addTabbedWindow:ordered:NSWindowAbove]`).
    ///
    /// Returns `true` when invoked on two distinct, live, titled, non-panel macOS windows whose
    /// `tabbingMode` is not [`MacTabbingMode::Disallowed`](crate::MacTabbingMode::Disallowed).
    /// Returns `false` as a no-op when either window is closed, both handles refer to the same
    /// window, either is a non-activating panel, borderless, or disallowed, off the UI thread, or
    /// on non-macOS, headless, and web runs. Call on the UI thread.
    ///
    /// ```no_run
    /// use rune::WindowHandle;
    ///
    /// fn group_tabs(primary: &WindowHandle, secondary: &WindowHandle) -> bool {
    ///     primary.add_tabbed_window(secondary)
    /// }
    /// ```
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn add_tabbed_window(&self, other: &WindowHandle) -> bool {
        #[cfg(target_os = "macos")]
        {
            let (Ok(host), Ok(tab)) = (self.window(), other.window()) else { return false };
            crate::platform::macos::tabbing::add_tabbed_window(&host, &tab)
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Merges all open macOS windows sharing this window's `tabbingIdentifier` into a single
    /// native `NSWindowTabGroup` (`-[NSWindow mergeAllWindows:]`), matching `Window -> Merge All
    /// Windows`.
    ///
    /// Returns `true` when invoked on a live, titled, non-panel macOS window whose `tabbingMode`
    /// is not [`MacTabbingMode::Disallowed`](crate::MacTabbingMode::Disallowed); returns `false`
    /// otherwise and on non-macOS, headless, or web runs. Call on the UI thread.
    pub fn merge_all_windows(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            let Ok(window) = self.window() else { return false };
            crate::platform::macos::tabbing::merge_all_windows(&window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Shows or hides this window's native macOS tab bar (`-[NSWindow toggleTabBar:]`).
    ///
    /// Returns `true` when invoked on a live, titled, non-panel macOS window whose `tabbingMode`
    /// is not [`MacTabbingMode::Disallowed`](crate::MacTabbingMode::Disallowed); returns `false`
    /// otherwise and on non-macOS, headless, or web runs. Call on the UI thread.
    pub fn toggle_tab_bar(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            let Ok(window) = self.window() else { return false };
            crate::platform::macos::tabbing::toggle_tab_bar(&window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}

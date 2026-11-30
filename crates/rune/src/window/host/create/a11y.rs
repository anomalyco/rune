//! The window's accessibility adapter: when it is made, and the one a Windows window makes after
//! its first frame.

use super::*;

impl Host {
    /// UI Automation's (or the platform's) accessibility adapter for the window.
    pub(in crate::window) fn a11y_adapter(&self, window: &Window) -> Option<crate::a11y::Adapter> {
        let handle = self.native_handle.clone();
        crate::a11y::Adapter::new(window, Arc::new(move || handle.send(WakeEvent::A11y)))
    }

    /// Whether the window opened without its accessibility adapter and its first frame is up.
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn a11y_owed(&self) -> bool {
        self.win.as_ref().is_some_and(|w| w.native.a11y_start == native::A11yStart::AfterFirstFrame && w.first_frame.ready())
    }

    /// Windows: the accessibility adapter a window opened without, in a turn after its first
    /// frame (`post_frame`); assistive clients hear the window's content change so they ask again.
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn a11y_after_frame(&mut self) {
        if !self.a11y_owed() { return; }
        let Some(w) = self.win.as_ref() else { return };
        let adapter = self.a11y_adapter(&w.window);
        crate::marks::mark("window.a11y");
        let Some(w) = self.win.as_mut() else { return };
        w.native.a11y_start = native::A11yStart::Made;
        w.a11y = adapter;
        if let Some(a) = &w.a11y { a.notify_structure(); }
    }
}

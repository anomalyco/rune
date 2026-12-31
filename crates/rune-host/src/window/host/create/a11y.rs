//! The window's accessibility adapter: when it is made, and the one a Windows or Linux window
//! makes after its first frame.

use super::*;

/// Whether host window accessibility adapter creation is enabled for this process.
#[doc(hidden)] pub const fn a11y_adapter_allowed(env_disabled: bool) -> bool {
    !env_disabled
}

/// Initial deferred/eager accessibility start state when a native window is created.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub const fn initial_a11y_start(assistive_active: bool, env_disabled: bool) -> native::A11yStart {
    if env_disabled || assistive_active {
        native::A11yStart::Made
    } else {
        native::A11yStart::AfterFirstFrame
    }
}

/// Whether a deferred Windows/Linux accessibility adapter is still owed after the first frame.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[cfg_attr(any(target_os = "macos", not(feature = "accessibility")), allow(dead_code))]
#[doc(hidden)] pub fn a11y_owed_for(start: native::A11yStart, first_frame_ready: bool, env_disabled: bool) -> bool {
    !env_disabled && start.owed(first_frame_ready)
}

/// Whether macOS post-frame setup should create the deferred accessibility adapter.
#[cfg(any(target_os = "macos", all(any(test, feature = "test-hooks"), any(target_os = "windows", target_os = "linux"))))]
#[doc(hidden)] pub fn macos_post_frame_needs_a11y(start: native::A11yStart, has_adapter: bool, env_disabled: bool) -> bool {
    !env_disabled && start == native::A11yStart::AfterFirstFrame && !has_adapter
}

impl Host {
    /// UI Automation's (or AT-SPI's) accessibility adapter for the window.
    #[doc(hidden)] pub fn a11y_adapter(&self, window: &Window) -> Option<crate::a11y_host::Adapter> {
        if !a11y_adapter_allowed(crate::a11y::env_a11y_disabled()) {
            return None;
        }
        let handle = self.native_handle.clone();
        crate::a11y_host::Adapter::new(window, Arc::new(move || handle.send(WakeEvent::A11y)))
    }

    /// Whether the window opened without its accessibility adapter and its first frame is up.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[cfg_attr(not(feature = "accessibility"), allow(dead_code))]
    #[doc(hidden)] pub fn a11y_owed(&self) -> bool {
        let disabled = crate::a11y::env_a11y_disabled();
        self.win.as_ref().is_some_and(|w| a11y_owed_for(w.native.a11y_start, w.first_frame.ready(), disabled))
    }

    /// The accessibility adapter a window opened without, in the first turn after its first frame
    /// (`post_frame` on Windows, `a11y_turn` on Linux). On Windows assistive clients hear the
    /// window's content change so they ask again; on Linux the turn's own sync sends the tree, and
    /// the focus and place its events carried while it had no adapter are restored first.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[cfg_attr(not(feature = "accessibility"), allow(dead_code))]
    #[doc(hidden)] pub fn a11y_after_frame(&mut self) {
        if !self.a11y_owed() { return; }
        let Some(w) = self.win.as_ref() else { return };
        let adapter = self.a11y_adapter(&w.window);
        crate::marks::mark("window.a11y");
        let popup_owns_focus = self.app.rt().shared_popup_owns_focus();
        let Some(w) = self.win.as_mut() else { return };
        w.native.a11y_start = w.native.a11y_start.made();
        w.a11y = adapter;
        #[cfg(target_os = "windows")]
        if let Some(a) = &mut w.a11y {
            a.set_focus_suppressed(popup_owns_focus);
            a.notify_structure();
        }
        #[cfg(target_os = "linux")]
        if let Some(a) = &mut w.a11y {
            a.set_focus_suppressed(popup_owns_focus);
            a.focus(w.window.has_focus());
            if let (Ok(outer), Ok(inner)) = (w.window.outer_position(), w.window.inner_position()) {
                let rect = |p: winit::dpi::PhysicalPosition<i32>, s: winit::dpi::PhysicalSize<u32>| [f64::from(p.x), f64::from(p.y), f64::from(s.width), f64::from(s.height)];
                a.bounds(rect(outer, w.window.outer_size()), rect(inner, w.window.inner_size()));
            }
        }
    }

    /// Installs macOS window pieces deferred past `flush_launch_transaction()`: the accessibility
    /// adapter (when no assistive client was active at window creation) and drag-and-drop
    /// registration (`registerForDraggedTypes:`). Runs on the same startup turn after Frame 1 has
    /// flushed to WindowServer and before any user interaction.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn finish_macos_post_frame_setup(&mut self) {
        if self.life.finished() {
            return;
        }
        let disabled = crate::a11y::env_a11y_disabled();
        let need_a11y = self.win.as_ref().is_some_and(|w| {
            macos_post_frame_needs_a11y(w.native.a11y_start, w.a11y.is_some(), disabled)
        });
        if need_a11y {
            let adapter = self.win.as_ref().and_then(|w| self.a11y_adapter(&w.window));
            crate::marks::mark("window.a11y");
            let popup_owns_focus = self.app.rt().shared_popup_owns_focus();
            if let Some(w) = self.win.as_mut() {
                w.native.a11y_start = w.native.a11y_start.made();
                w.a11y = adapter;
                if let Some(a) = &mut w.a11y {
                    a.set_focus_suppressed(popup_owns_focus);
                    a.focus(w.window.has_focus());
                }
            }
        }
        if let Some(w) = self.win.as_mut() && w.native._drop.is_none() {
            w.native._drop = crate::platform::macos::drop::install(&w.window);
        }
    }
}

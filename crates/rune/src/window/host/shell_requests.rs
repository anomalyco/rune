//! What handlers and updates ask of the window itself, carried out by `Host::shell`:
//! minimizing it and showing the title they set.

use super::Host;

fn minimize_ignored(what: &str) {
    if cfg!(debug_assertions) { eprintln!("rune: minimize ignored: {what} can't minimize"); }
}

/// Whether a shown window is allowed to carry out a minimize request.
///
/// Panels, launchers, and click-through overlays never minimize. Decorated windows minimize
/// whenever `WindowButtons::MINIMIZE` is enabled. Borderless windows minimize on Windows and
/// Linux when resizable and `WindowButtons::MINIMIZE` is enabled, so apps drawing their own
/// frame can minimize; macOS AppKit cannot miniaturize borderless `NSWindow`s, and
/// non-resizable borderless windows (HUDs, pop-ups, launchers) remain rejected.
pub(in crate::window) fn can_minimize(
    is_macos: bool,
    is_panel: bool,
    click_through: bool,
    borderless: bool,
    resizable: bool,
    has_minimize_button: bool,
) -> Result<(), &'static str> {
    if is_panel { return Err("a panel"); }
    if click_through { return Err("an overlay"); }
    if !has_minimize_button { return Err("a window without a minimize button"); }
    if borderless && (is_macos || !resizable) {
        return Err("a window without a minimize button");
    }
    Ok(())
}

impl Host {
    /// `Tx::minimize` and `AppHandle::minimize`: miniaturize on macOS, `set_minimized`
    /// elsewhere. A hidden window, a panel or launcher, a click-through overlay, a non-resizable
    /// borderless window, a macOS borderless window, and a window without a minimize button
    /// ignore it.
    pub(in crate::window) fn minimize(&mut self) {
        let Some(w) = self.win.as_mut().filter(|_| self.life.shown()) else { return minimize_ignored("a hidden window") };
        let is_panel = w.is_panel() || self.macos_window.launcher;
        let has_minimize_button = w.window.enabled_buttons().contains(winit::window::WindowButtons::MINIMIZE);
        if let Err(reason) = can_minimize(
            cfg!(target_os = "macos"),
            is_panel,
            self.options.click_through,
            self.options.borderless,
            self.options.resizable,
            has_minimize_button,
        ) {
            return minimize_ignored(reason);
        }
        #[cfg(target_os = "macos")]
        { w.native.prime.stop(); }
        w.window.set_minimized(true);
        self.placement_watch.mark_dirty();
    }

    /// `Tx::set_title`: shows a title set since the window last showed one, hidden or covered
    /// as it may be. A window created later opens with the current title (`try_create`).
    pub(in crate::window) fn show_title(&mut self) {
        if let Some(title) = self.app.rt_mut().host.window_title.take_change() && let Some(w) = &self.win { w.window.set_title(title); }
    }

    /// `Tx::set_color_scheme`: applies a per-window color scheme set since the shell last
    /// checked, retaining it on `Host` across native window recreation.
    pub(in crate::window) fn apply_tx_color_scheme(&mut self) {
        if let Some(scheme) = self.app.rt_mut().host.window_color_scheme.take() {
            self.set_color_scheme(scheme);
        }
    }

    /// `Tx::set_window_backdrop`: applies a per-window system backdrop requested since the shell
    /// last checked, retaining it on `Host` across native window recreation.
    pub(in crate::window) fn apply_tx_window_backdrop(&mut self) {
        if let Some(backdrop) = self.app.rt_mut().host.window_backdrop_request.take() {
            self.set_window_backdrop(backdrop);
        }
    }

    /// `Tx::set_resize_anchor`: applies a per-window resize anchor requested since the shell or
    /// frame request last checked, retaining it on `Host` across native window recreation.
    pub(in crate::window) fn apply_tx_resize_anchor(&mut self) {
        if let Some(anchor) = self.app.rt_mut().host.window_resize_anchor.take() {
            self.set_resize_anchor(anchor);
        }
    }

    /// `Tx::set_window_size_limits`: applies per-window content size limits requested since the
    /// shell or frame request last checked, retaining them on `Host` across native recreation.
    pub(in crate::window) fn apply_tx_size_limits(&mut self) {
        if let Some(limits) = self.app.rt_mut().host.window_size_limits.take() {
            self.set_size_limits(limits);
        }
    }

    /// `Tx::set_window_aspect_ratio`: applies a per-window content aspect ratio requested
    /// since the shell last checked, retaining it on `Host` across native window recreation.
    pub(in crate::window) fn apply_tx_aspect_ratio(&mut self) {
        if let Some(ratio) = self.app.rt_mut().host.window_aspect_ratio.take() {
            self.set_aspect_ratio(ratio);
        }
    }

    /// `Tx::set_keep_awake`: applies a per-window keep-awake toggle requested since the shell
    /// last checked, retaining it across native window recreation.
    pub(in crate::window) fn apply_tx_keep_awake(&mut self) {
        if let Some(keep_awake) = self.app.rt_mut().host.window_keep_awake.take() {
            self.set_keep_awake(keep_awake);
        }
    }

    /// `Tx::set_represented_file` and `Tx::set_document_edited`: applies macOS document state
    /// changes set since the shell last checked. Retained in `HostState` across native window
    /// recreation; no-op off macOS.
    pub(in crate::window) fn apply_tx_macos_document(&mut self) {
        if self.win.is_none() { return; }
        let represented_change = self.app.rt_mut().host.represented_file.take_change().cloned();
        let edited_change = self.app.rt_mut().host.document_edited.take_change().copied();
        #[cfg(target_os = "macos")]
        if let Some(w) = &self.win {
            if let Some(path) = represented_change {
                let fallback_title = self.app.rt().host.window_title.current().unwrap_or(self.geometry.title);
                crate::platform::macos::document::set_represented_file(
                    &w.window,
                    path.as_deref(),
                    self.macos_window.title_from_file,
                    Some(fallback_title),
                );
            }
            if let Some(edited) = edited_change {
                crate::platform::macos::document::set_document_edited(&w.window, edited);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (represented_change, edited_change);
    }
}

#[cfg(test)]
#[path = "shell_requests_tests.rs"]
mod tests;

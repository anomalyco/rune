//! The window's creation plan: its attributes, size, visibility, frame and opening mode.

use super::*;

/// What the window is created with, and what the rest of creation still needs from it.
pub(in crate::window::host) struct WindowPlan {
    pub(in crate::window::host) attrs: winit::window::WindowAttributes,
    /// The size the attributes asked for, which only macOS reads again (its nonactivating panel).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window::host) size: (f32, f32),
    pub(in crate::window::host) launcher: bool,
    pub(in crate::window::host) visible: bool,
    pub(in crate::window::host) effective_theme: Option<winit::window::Theme>,
    pub(in crate::window::host) chrome: crate::tooling::Chrome,
    pub(in crate::window::host) focus: bool,
    #[cfg(target_os = "windows")]
    pub(in crate::window::host) open_as: crate::windows::OpenAs,
}

impl Host {
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_variables))]
    pub(in crate::window::host) fn window_plan(&mut self, event_loop: &ActiveEventLoop, token: Option<String>, focus: bool) -> WindowPlan {
        let size = self.args.size.unwrap_or(self.geometry.size);
        let launcher = self.launcher();
        let visible = create_visible(launcher, self.started, self.options.visible);
        let effective_theme = self.window_theme();
        #[allow(unused_mut)]
        let mut attrs = self.options.attributes_with_theme(
            self.app.rt().host.window_title.current().unwrap_or(self.geometry.title),
            size,
            self.geometry.min_size,
            visible,
            effective_theme,
        ).with_active(focus);
        #[cfg(target_os = "macos")]
        if self.macos_window.nonactivating_panel { attrs = attrs.with_visible(false).with_active(false); }
        #[cfg(target_os = "macos")]
        let mac_screens = (self.logical_position.is_none() && self.options.position.is_some())
            .then(crate::platform::macos::screen_bounds);
        #[cfg(target_os = "macos")]
        let mac_screens_ref = mac_screens.as_ref().map(|(s, f)| (s.as_slice(), *f));
        #[cfg(not(target_os = "macos"))]
        let mac_screens_ref = None;
        attrs = crate::window::placement::apply_initial_position_attrs(
            attrs,
            self.logical_position,
            &self.options,
            mac_screens_ref,
        );
        let panel = cfg!(target_os = "macos") && self.macos_window.nonactivating_panel;
        let plan = self.reopen.create_plan(self.options.resizable, panel);
        #[cfg(target_os = "windows")]
        let open_as = plan.open_as;
        attrs = apply_create_plan(attrs, plan, cfg!(target_os = "windows"));
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            attrs = crate::windows::apply_unix_app_id(attrs, self.app_id.as_deref(), crate::tooling::app_id());
            attrs = crate::platform::app_icon::with_icon(attrs);
            if self.float_on_open { attrs = float_on_open::fixed(attrs, &self.options, size); }
            if let Some(token) = token {
                let token = winit::window::ActivationToken::from_raw(token);
                attrs = winit::platform::startup_notify::WindowAttributesExtStartupNotify::with_activation_token(attrs, token);
            }
        }
        // Where the Wayland compositor draws no frame, a titlebar's window opens without winit's
        // own, so its grey bar never shows above the app's: Rune draws the caption buttons and
        // the resize edges (`titlebar::linux`).
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.titlebar.is_some() && crate::titlebar::linux::choose(event_loop) { attrs = attrs.with_decorations(false); }
        let chrome = frame_chrome(self.chrome, self.titlebar, self.app.rt().titlebar_set());
        #[cfg(target_os = "macos")]
        let attrs = self.macos_window.apply_attributes(attrs, self.options.borderless, chrome.full_size_content);
        // Windows opens it hidden, then shows it cloaked until its first frame lands
        // (`Cloak`), so it never comes on screen empty. The show doesn't activate it: the cloak
        // does as it lifts, so the text services' start-up follows the frame.
        #[cfg(target_os = "windows")]
        let focus = focus && !self.no_activate();
        #[cfg(target_os = "windows")]
        let attrs = self.windows_window.apply_attributes(crate::platform::app_icon::with_icon(winit::platform::windows::WindowAttributesExtWindows::with_drag_and_drop(attrs.with_visible(false).with_active(false), false)));
        WindowPlan { attrs, size, launcher, visible, effective_theme, chrome, focus, #[cfg(target_os = "windows")] open_as }
    }
}

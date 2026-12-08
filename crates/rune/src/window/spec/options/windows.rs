//! Win32 window creation options (`WindowsWindowOptions`).

/// Win32 properties for an ordinary window, reapplied on native recreation and ignored on other
/// platforms. Omitted properties keep winit's defaults.
///
/// ```no_run
/// use rune::{App, AppSpec, WindowOptions, WindowsWindowOptions, el};
///
/// let options = WindowOptions { borderless: true, always_on_top: true, ..Default::default() }
///     .windows(
///         WindowsWindowOptions::default()
///             .exclude_from_capture(true)
///             .no_activate(true)
///             .tool_window(true)
///             .undecorated_shadow(true),
///     );
/// App::new(AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| el()))
///     .configured_options(options)
///     .run();
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsWindowOptions {
    pub(crate) exclude_from_capture: Option<bool>,
    pub(crate) no_activate: bool,
    pub(crate) tool_window: bool,
    pub(crate) skip_taskbar: bool,
    pub(crate) undecorated_shadow: Option<bool>,
    pub(crate) composition_topmost: bool,
}

impl WindowsWindowOptions {
    /// Requests `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` (`true`) or `WDA_NONE`
    /// (`false`) before the window shows. Unset leaves Windows' default affinity unchanged.
    /// Portable [`App::exclude_from_capture`](crate::App::exclude_from_capture) and
    /// [`WindowHandle::set_exclude_from_capture`](crate::WindowHandle::set_exclude_from_capture)
    /// override this when set. Capture exclusion is native best effort, not a security boundary.
    ///
    /// ```no_run
    /// use rune::WindowsWindowOptions;
    ///
    /// let opts = WindowsWindowOptions::default().exclude_from_capture(true);
    /// let _ = opts;
    /// ```
    pub fn exclude_from_capture(mut self, exclude: bool) -> Self {
        self.exclude_from_capture = Some(exclude);
        self
    }

    /// Sets `WS_EX_NOACTIVATE` on the window and skips foreground activation on every reveal
    /// (create, show, and open), so clicking or showing the window does not take focus from
    /// another app. Reapplied after style-changing window operations and across recreation.
    ///
    /// ```no_run
    /// use rune::WindowsWindowOptions;
    ///
    /// let opts = WindowsWindowOptions::default().no_activate(true);
    /// let _ = opts;
    /// ```
    pub fn no_activate(mut self, enabled: bool) -> Self {
        self.no_activate = enabled;
        self
    }

    /// Sets `WS_EX_TOOLWINDOW` (and clears `WS_EX_APPWINDOW`) so the window stays off the
    /// taskbar and Alt-Tab switcher. Reapplied after style-changing window operations and across
    /// recreation. To hide only the taskbar button while keeping normal window chrome and
    /// Alt-Tab behavior, use [`Self::skip_taskbar`].
    ///
    /// ```no_run
    /// use rune::WindowsWindowOptions;
    ///
    /// let opts = WindowsWindowOptions::default().tool_window(true);
    /// let _ = opts;
    /// ```
    pub fn tool_window(mut self, enabled: bool) -> Self {
        self.tool_window = enabled;
        self
    }

    /// Hides (`true`) or keeps (`false`) the window's taskbar button via COM `ITaskbarList`
    /// (`DeleteTab` / `AddTab`) without setting `WS_EX_TOOLWINDOW`, preserving standard window
    /// chrome (normal caption bar and minimize/maximize buttons) and Alt-Tab behavior.
    ///
    /// Reapplied across show/hide cycles, style-changing operations, native window recreation,
    /// and Explorer taskbar restarts (`TaskbarCreated` / `TaskbarButtonCreated`). Defaults to
    /// `false` (ordinary windows incur no COM initialization). Ignored on non-Windows platforms.
    ///
    /// ```no_run
    /// use rune::WindowsWindowOptions;
    ///
    /// let opts = WindowsWindowOptions::default().skip_taskbar(true);
    /// let _ = opts;
    /// ```
    pub fn skip_taskbar(mut self, skip: bool) -> Self {
        self.skip_taskbar = skip;
        self
    }

    /// Requests the system drop shadow on a borderless (`WindowOptions { borderless: true, .. }`)
    /// window via winit's `with_undecorated_shadow`. Omitted keeps winit's default (`false`).
    /// Retained across native recreation and ignored on non-Windows platforms.
    ///
    /// Client-area sizing stays unchanged; visible system borders and rounded corners depend on
    /// the Windows version and window state (for example maximized or snapped), and Windows may
    /// show a thin 1px top border line when enabled.
    ///
    /// ```no_run
    /// use rune::{WindowOptions, WindowsWindowOptions};
    ///
    /// let opts = WindowOptions { borderless: true, ..Default::default() }
    ///     .windows(WindowsWindowOptions::default().undecorated_shadow(true));
    /// let _ = opts;
    /// ```
    pub fn undecorated_shadow(mut self, enabled: bool) -> Self {
        self.undecorated_shadow = Some(enabled);
        self
    }

    /// Places a transparent DX12 DirectComposition window's swap chain in the HWND's
    /// `topmost = true` target slot (`IDCompositionDevice::CreateTargetForHwnd(hwnd, true)`),
    /// leaving the `topmost = false` slot exclusively free for an external
    /// `Windows.UI.Composition` `DesktopWindowTarget` to render underneath Rune's premultiplied
    /// UI surface.
    ///
    /// When enabled, Rune's built-in `windows-system-material` compositor is explicitly disabled
    /// on this window so the two targets never collide on the `topmost = false` slot. Defaults to
    /// `false`. Ignored for opaque windows, non-DirectComposition swap chains, and non-Windows
    /// platforms.
    ///
    /// ```no_run
    /// use rune::{WindowOptions, WindowsWindowOptions};
    ///
    /// let opts = WindowOptions { transparent: true, ..Default::default() }
    ///     .windows(WindowsWindowOptions::default().composition_topmost(true));
    /// let _ = opts;
    /// ```
    pub fn composition_topmost(mut self, enabled: bool) -> Self {
        self.composition_topmost = enabled;
        self
    }

    /// Effective capture exclusion, with portable `exclude_from_capture` taking precedence over
    /// `self.exclude_from_capture` when set.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub(crate) fn effective_exclude_from_capture(&self, portable: Option<bool>) -> Option<bool> {
        portable.or(self.exclude_from_capture)
    }

    /// Applies Windows creation-time winit attributes without changing defaults when unset.
    #[cfg(target_os = "windows")]
    pub(crate) fn apply_attributes(&self, mut attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
        if let Some(shadow) = self.undecorated_shadow {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_undecorated_shadow(shadow);
        }
        attrs
    }
}

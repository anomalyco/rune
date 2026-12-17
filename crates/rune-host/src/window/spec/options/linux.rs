//! Linux/BSD window creation options (`LinuxWindowOptions`).

/// Linux/BSD properties for an ordinary window, reapplied on native recreation and ignored on
/// other platforms. Omitted properties keep winit's defaults.
///
/// ```no_run
/// use rune::{App, AppSpec, WindowOptions, el};
///
/// let options = WindowOptions::default()
///     .borderless(true)
///     .always_on_top(true)
///     .linux(|l| l.skip_taskbar(true));
/// App::new(AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| el()))
///     .window_options(options)
///     .run();
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxWindowOptions {
    #[doc(hidden)] pub skip_taskbar: bool,
}

impl LinuxWindowOptions {
    /// Hints that the window should be omitted from (`true`) or shown in (`false`) the desktop
    /// taskbar / window list on X11 via EWMH `_NET_WM_STATE_SKIP_TASKBAR`.
    ///
    /// On X11, Rune defers initial mapping until `_NET_WM_STATE_SKIP_TASKBAR` is merged into the
    /// unmapped window's `_NET_WM_STATE` property and synced with the X server, so the window
    /// manager observes the hint on initial `MapWindow` without flashing a taskbar entry. The
    /// hint is re-applied before re-mapping across hide/show cycles (updating `_NET_WM_STATE`
    /// while withdrawn and sending an EWMH `_NET_WM_STATE` root `ClientMessage` if already
    /// mapped) and across native window recreations.
    ///
    /// Defaults to `false`. On Wayland (`xdg-shell` exposes no taskbar-skip protocol) and on
    /// non-Linux/BSD platforms, this option is a no-op.
    ///
    /// ```no_run
    /// use rune::LinuxWindowOptions;
    ///
    /// let opts = LinuxWindowOptions::default().skip_taskbar(true);
    /// let _ = opts;
    /// ```
    pub const fn skip_taskbar(mut self, skip: bool) -> Self {
        self.skip_taskbar = skip;
        self
    }
}

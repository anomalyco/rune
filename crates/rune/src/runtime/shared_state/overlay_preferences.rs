//! Preferences an overlay inherits from its app (and an app from nothing).
//!
//! Kept beside [`CoreSettings`](super::CoreSettings) and `SharedWindowDefaults` because it is the
//! overlay-shaped projection of the same runtime settings: one [`Option`] per setting, so an
//! overlay overrides exactly what it set and inherits the rest.

/// What an overlay inherits from its app, and what it overrides itself.
///
/// One preference per setting: `Some` is a value the overlay or app chose, `None` inherits from
/// the app. `wheel_line` is doubly optional so an explicit platform default (`Some(None)`) stays
/// distinguishable from inheriting the app's choice (`None`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct OverlayPreferences {
    pub(crate) font_smoothing: Option<crate::FontSmoothing>,
    pub(crate) wheel_glide: Option<bool>,
    pub(crate) wheel_curve: Option<crate::WheelCurve>,
    pub(crate) wheel_line: Option<Option<f32>>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) in_window_popup_menus: Option<bool>,
}

impl OverlayPreferences {
    /// Every preference an app or overlay collected, for a child to inherit.
    pub(crate) fn from_runtime<S: 'static>(runtime: &crate::app::RuntimeConfig<S>) -> Self {
        Self {
            font_smoothing: Some(runtime.font_smoothing),
            wheel_glide: Some(runtime.wheel_glide),
            wheel_curve: Some(runtime.wheel_curve),
            wheel_line: Some(runtime.wheel_line),
            trackpad_momentum: runtime.trackpad_momentum,
            in_window_popup_menus: Some(runtime.in_window_popup_menus),
        }
    }

    /// The preferences a shared secondary window inherits from its primary window.
    pub(crate) fn from_defaults(defaults: &super::SharedWindowDefaults) -> Self {
        Self {
            font_smoothing: Some(defaults.font_smoothing),
            wheel_glide: Some(defaults.wheel_glide),
            wheel_curve: Some(defaults.wheel_curve),
            wheel_line: Some(defaults.wheel_line),
            trackpad_momentum: defaults.trackpad_momentum,
            in_window_popup_menus: Some(defaults.in_window_popup_menus),
        }
    }

    /// Fills every preference this one leaves inherited (`None`) from `fallback`.
    pub(crate) fn resolve(self, fallback: Self) -> Self {
        Self {
            font_smoothing: self.font_smoothing.or(fallback.font_smoothing),
            wheel_glide: self.wheel_glide.or(fallback.wheel_glide),
            wheel_curve: self.wheel_curve.or(fallback.wheel_curve),
            wheel_line: self.wheel_line.or(fallback.wheel_line),
            trackpad_momentum: self.trackpad_momentum.or(fallback.trackpad_momentum),
            in_window_popup_menus: self.in_window_popup_menus.or(fallback.in_window_popup_menus),
        }
    }

    /// The app values this overlay still inherits: only the fields it left unset.
    ///
    /// Used when an app setting changes at runtime, so a field the overlay chose (or a handler
    /// later changed through `Runtime::set_*`) is never clobbered by an unrelated app change.
    pub(crate) fn inherited_from(self, app: Self) -> Self {
        fn inherited<T: Copy>(mine: Option<T>, app: Option<T>) -> Option<T> {
            if mine.is_some() { None } else { app }
        }
        Self {
            font_smoothing: inherited(self.font_smoothing, app.font_smoothing),
            wheel_glide: inherited(self.wheel_glide, app.wheel_glide),
            wheel_curve: inherited(self.wheel_curve, app.wheel_curve),
            wheel_line: inherited(self.wheel_line, app.wheel_line),
            trackpad_momentum: inherited(self.trackpad_momentum, app.trackpad_momentum),
            in_window_popup_menus: inherited(self.in_window_popup_menus, app.in_window_popup_menus),
        }
    }

    /// Applies every resolved preference to an overlay's or window's core.
    pub(crate) fn apply(self, core: &mut crate::runtime::RuntimeCore) {
        if let Some(mode) = self.font_smoothing { core.set_font_smoothing(mode); }
        if let Some(on) = self.wheel_glide { core.set_wheel_glide(on); }
        if let Some(curve) = self.wheel_curve { core.set_wheel_curve(curve); }
        if let Some(points) = self.wheel_line { core.set_wheel_line(points); }
        if let Some(on) = self.trackpad_momentum { core.set_trackpad_momentum(on); }
        if let Some(enabled) = self.in_window_popup_menus { core.set_in_window_popup_menus(enabled); }
    }
}
/// Preferred native light or dark appearance for a window or the whole application.
///
/// Follows CSS `color-scheme`, Electron's `nativeTheme.themeSource`, winit's `Option<Theme>`,
/// and AppKit's `NSAppearance` (`nil`, `NSAppearanceNameAqua`, `NSAppearanceNameDarkAqua`).
///
/// Set per-window at launch with [`App::color_scheme`](crate::App::color_scheme) or
/// [`WindowSpec::color_scheme`](crate::WindowSpec::color_scheme), update a window at runtime
/// with [`Tx::set_color_scheme`](crate::Tx::set_color_scheme) or
/// [`WindowHandle::set_color_scheme`](crate::WindowHandle::set_color_scheme), or override
/// the whole application with
/// [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme).
///
/// ```no_run
/// use rune::{App, AppSpec, ColorScheme, el};
///
/// App::new(AppSpec::new("Notes", (640.0, 480.0), || (), |_, _| el()))
///     .color_scheme(ColorScheme::Dark)
///     .run();
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    /// Follow the operating system's appearance (default). For a per-window setting,
    /// inherits the app-wide override set via
    /// [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme) when one is active.
    #[default]
    System,
    /// Force light native chrome and appearance.
    Light,
    /// Force dark native chrome and appearance.
    Dark,
}

impl ColorScheme {
    /// Resolves a window's effective scheme against the app-wide scheme: an explicit
    /// per-window `Light` or `Dark` overrides the app-wide scheme, while `System`
    /// inherits `app`.
    #[doc(hidden)] pub const fn effective_for_window(self, app: ColorScheme) -> ColorScheme {
        match self {
            ColorScheme::System => app,
            explicit => explicit,
        }
    }

    /// Resolves this scheme against the OS `system_dark` preference (`Light` → `false`,
    /// `Dark` → `true`, `System` → `system_dark`).
    #[doc(hidden)] pub const fn is_dark(self, system_dark: bool) -> bool {
        match self {
            ColorScheme::Dark => true,
            ColorScheme::Light => false,
            ColorScheme::System => system_dark,
        }
    }

    /// Resolves whether a window with this per-window scheme and `app`-wide scheme should draw
    /// dark chrome/backdrop given the OS's `system_dark` preference.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn effective_dark(self, app: ColorScheme, system_dark: bool) -> bool {
        self.effective_for_window(app).is_dark(system_dark)
    }

    /// Resolves whether native pop-up menus, system tooltips, and related surfaces should draw
    /// dark for a window with this effective scheme:
    /// - When the window's root has an opaque fill (`backdrop_dark == Some(dark)`), matches it so
    ///   custom-painted themes stay coherent.
    /// - When the window is transparent or the root has no opaque fill (`backdrop_dark == None`),
    ///   honors explicit `Light` / `Dark` and falls back to `system_dark` only for `System`.
    #[doc(hidden)] pub const fn surface_dark(self, backdrop_dark: Option<bool>, system_dark: bool) -> bool {
        match backdrop_dark {
            Some(dark) => dark,
            None => self.is_dark(system_dark),
        }
    }

    #[doc(hidden)] pub const fn to_u8(self) -> u8 {
        match self {
            ColorScheme::System => 0,
            ColorScheme::Light => 1,
            ColorScheme::Dark => 2,
        }
    }

    #[doc(hidden)] pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => ColorScheme::Light,
            2 => ColorScheme::Dark,
            _ => ColorScheme::System,
        }
    }

    /// AppKit `NSAppearanceName` corresponding to this scheme, or `None` for `System`.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    #[doc(hidden)] pub const fn macos_appearance_name(self) -> Option<&'static str> {
        match self {
            ColorScheme::System => None,
            ColorScheme::Light => Some("NSAppearanceNameAqua"),
            ColorScheme::Dark => Some("NSAppearanceNameDarkAqua"),
        }
    }
}

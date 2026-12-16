//! Pure-data system preference types and helpers shared between `rune-core` and `rune`
//! without pulling platform watchers or windowing crates into core or element layers.

#![forbid(unsafe_code)]

use crate::Color;

/// The user's accent colour, keyboard focus ring colour, and standard text selection highlight
/// colour, each for a light and a dark appearance. Read it with `system_accent`, or in a view
/// with `Cx::accent`, `Cx::focus_color`, and
/// `Cx::selection_color`, which pick the window's appearance and
/// re-run the view (and memos) when any colour changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemAccent {
    accent: [Color; 2],
    focus: [Color; 2],
    selection: [Color; 2],
}

impl SystemAccent {
    /// macOS's default blue (`#007AFF` light, `#0A84FF` dark), its focus ring at 50%, and its
    /// text selection highlight at 30%: what platforms without an accent setting, and headless
    /// runs, report.
    pub const DEFAULT: SystemAccent = SystemAccent::new(
        Color {
            r: 0.0,
            g: 0.194_618,
            b: 1.0,
            a: 1.0,
        },
        Color {
            r: 0.003_035,
            g: 0.230_74,
            b: 1.0,
            a: 1.0,
        },
    );

    /// An accent in light and dark, with focus rings at 50% alpha and text selection highlights at
    /// 30% alpha. For tests: `Runtime::set_system_accent(SystemAccent::new(..))`.
    pub const fn new(light: Color, dark: Color) -> SystemAccent {
        SystemAccent {
            accent: [light, dark],
            focus: [half(light), half(dark)],
            selection: [selection_tint(light), selection_tint(dark)],
        }
    }

    /// The same accent with focus rings in these colours.
    pub const fn with_focus(self, light: Color, dark: Color) -> SystemAccent {
        SystemAccent {
            focus: [light, dark],
            ..self
        }
    }

    /// The same accent with text selection highlights in these colours.
    pub const fn with_selection(self, light: Color, dark: Color) -> SystemAccent {
        SystemAccent {
            selection: [light, dark],
            ..self
        }
    }

    /// The accent colour for a dark or light appearance.
    pub fn accent(&self, dark: bool) -> Color {
        self.accent[dark as usize]
    }

    /// The keyboard focus ring colour for a dark or light appearance.
    ///
    /// macOS reads `NSColor.keyboardFocusIndicatorColor`; Windows, Linux, Android, iOS, other
    /// platforms and headless runs report [`Self::accent`] at 50% alpha (as constructed by
    /// [`SystemAccent::new`]). Apps that want WinUI's primary-text focus stroke can pass an
    /// explicit focus-ring colour on their elements.
    pub fn focus(&self, dark: bool) -> Color {
        self.focus[dark as usize]
    }

    /// The standard (non-high-contrast) text selection highlight colour for a dark or light
    /// appearance.
    ///
    /// macOS reads `NSColor.selectedTextBackgroundColor`, Windows reads
    /// `GetSysColor(COLOR_HIGHLIGHT)`, Android reads `android.R.attr.textColorHighlight` when the
    /// activity theme defines it, and Linux, iOS, web, and headless runs report [`Self::accent`]
    /// at 30% alpha (as constructed by [`SystemAccent::new`]).
    pub fn selection(&self, dark: bool) -> Color {
        self.selection[dark as usize]
    }
}

const fn half(c: Color) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a * 0.5,
    }
}

const fn selection_tint(c: Color) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a * 0.3,
    }
}

impl Default for SystemAccent {
    fn default() -> Self {
        SystemAccent::DEFAULT
    }
}

/// The colours a system contrast theme asks every app to paint with (Windows' Contrast themes,
/// CSS `forced-colors`' system colours), in linear sRGB as Rune's colours are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemContrast {
    /// A window's ground (`Canvas`, `COLOR_WINDOW`).
    pub window: Color,
    /// Text on it (`CanvasText`, `COLOR_WINDOWTEXT`).
    pub text: Color,
    /// A selection, a focus ring, a checked control (`Highlight`, `COLOR_HIGHLIGHT`).
    pub highlight: Color,
    /// Text on [`Self::highlight`] (`HighlightText`, `COLOR_HIGHLIGHTTEXT`).
    pub highlight_text: Color,
    /// Disabled text (`GrayText`, `COLOR_GRAYTEXT`).
    pub disabled: Color,
    /// A button's face and text (`ButtonFace`, `ButtonText`).
    pub button: Color,
    pub button_text: Color,
    /// A link (`LinkText`, `COLOR_HOTLIGHT`).
    pub link: Color,
}

/// Default double-click interval (seconds) when the platform reports none or headless.
#[doc(hidden)]
pub const DEFAULT_DOUBLE_CLICK_SECS: f64 = 0.5;
/// Sane OS bounds for a double-click interval in seconds (matching `50..=5000` ms).
#[doc(hidden)]
pub const MIN_DOUBLE_CLICK_SECS: f64 = 0.05;
#[doc(hidden)]
pub const MAX_DOUBLE_CLICK_SECS: f64 = 5.0;

/// Sanitizes a double-click interval in seconds: finite values in `0.05..=5.0` s pass through,
/// while NaN, infinite, non-positive, or out-of-range values fall back to `0.5` s.
#[doc(hidden)]
pub fn sanitize_double_click_interval(secs: f64) -> f64 {
    if secs.is_finite() && (MIN_DOUBLE_CLICK_SECS..=MAX_DOUBLE_CLICK_SECS).contains(&secs) {
        secs
    } else {
        DEFAULT_DOUBLE_CLICK_SECS
    }
}

/// The system's "Show scroll bars" preference (System Settings › Appearance on macOS;
/// Settings › Accessibility › Visual effects › "Always show scrollbars" on Windows; GNOME
/// `org.gnome.desktop.interface` `overlay-scrolling` on Linux).
///
/// Read it with `system_scroll_bars`, or in a view with `Cx::scroll_bars`
/// and `Cx::overlay_scroll_bars`, which re-run the view and its
/// memos when the preference or connected pointing device changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollBars {
    /// Follow the connected pointing device (`NSScroller.preferredScrollerStyle` on macOS):
    /// overlay with a trackpad or touch surface, always shown with a mouse.
    Automatic,
    /// Overlay over the content while scrolling and fade out after a short rest.
    #[default]
    WhenScrolling,
    /// Show whenever content overflows.
    Always,
}

impl ScrollBars {
    /// Whether scroll bars overlay and fade out at rest, given whether the pointing device prefers
    /// overlay scrollers (`NSScroller.preferredScrollerStyle == .overlay` on macOS). iOS always
    /// uses overlay scroll bars.
    pub const fn is_overlay(self, scroller_overlay: bool) -> bool {
        #[cfg(target_os = "ios")]
        {
            let _ = scroller_overlay;
            return true;
        }
        #[cfg(not(target_os = "ios"))]
        match self {
            Self::Automatic => scroller_overlay,
            Self::WhenScrolling => true,
            Self::Always => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SystemScrollBars {
    pub bars: ScrollBars,
    pub scroller_overlay: bool,
    /// A click in the track jumps to the spot clicked instead of paging toward it.
    pub jump_to_click: bool,
}

impl SystemScrollBars {
    pub const DEFAULT: Self = Self {
        bars: ScrollBars::WhenScrolling,
        scroller_overlay: true,
        jump_to_click: false,
    };

    pub const fn is_overlay(self) -> bool {
        self.bars.is_overlay(self.scroller_overlay)
    }

    pub const fn with_override(self, bars: Option<ScrollBars>) -> Self {
        match bars {
            Some(bars) => Self { bars, ..self },
            None => self,
        }
    }
}

impl Default for SystemScrollBars {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Live platform status of per-window system shortcut inhibition, read via
/// `Cx::shortcuts_inhibit_status`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShortcutsInhibitStatus {
    /// System shortcut inhibition is not currently active (not requested, window unfocused,
    /// hidden, minimized, closed, compositor inactive, or web outside fullscreen).
    #[default]
    Inactive,
    /// System shortcut inhibition is active for this focused window.
    Active,
    /// System shortcut inhibition requires an OS permission that is not currently granted (for
    /// example macOS Accessibility trust). Rune checks trust without prompting.
    PermissionRequired,
    /// The current platform, display server, or browser does not support inhibiting system
    /// shortcuts.
    Unsupported,
}

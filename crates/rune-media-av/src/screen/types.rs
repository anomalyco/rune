//! Core configuration, metadata, target, and error types for screen and window capture.

#![forbid(unsafe_code)]

use super::clean_string;
use std::fmt;

/// Whether the application renders its own screen-share picker or delegates to the OS/browser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScreenPickerKind {
    /// The app can enumerate displays and windows via [`ScreenSource::list`](super::ScreenSource::list) and pass the chosen
    /// [`ScreenTarget::Source`] to [`ScreenCapture::start`](super::ScreenCapture::start).
    #[default]
    InApp,
    /// The OS compositor or browser owns the picker UI; [`ScreenSource::list`](super::ScreenSource::list) returns an empty
    /// list and callers start capture with [`ScreenTarget::SystemPicker`].
    SystemOwned,
}

/// Kind of shareable screen source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScreenSourceKind {
    /// An entire physical or virtual display.
    #[default]
    Display,
    /// A single application window.
    Window,
}

/// Metadata describing a shareable display or window.
///
/// ```
/// use rune_media_av::{ScreenSourceInfo, ScreenSourceKind};
///
/// let src = ScreenSourceInfo::new(
///     "display:1",
///     ScreenSourceKind::Display,
///     "Display 1 (Main)",
///     None,
///     [2560, 1440],
/// );
/// assert_eq!(src.id(), "display:1");
/// assert_eq!(src.kind(), ScreenSourceKind::Display);
/// assert_eq!(src.title(), "Display 1 (Main)");
/// assert_eq!(src.app_name(), None);
/// assert_eq!(src.size_px(), [2560, 1440]);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ScreenSourceInfo {
    /// Stable platform identifier passed back to [`ScreenTarget::Source`] and
    /// [`ScreenSource::thumbnail`](super::ScreenSource::thumbnail).
    pub id: String,
    /// Whether this entry is a display or a window.
    pub kind: ScreenSourceKind,
    /// Human-readable display or window title.
    pub title: String,
    /// Owning application name when available (typically `None` for displays).
    pub app_name: Option<String>,
    /// Source dimensions `[width, height]` in pixels (`[0, 0]` when unknown).
    pub size_px: [u32; 2],
    /// Platform window number matching `WindowHandle::window_number` /
    /// `OverlayHandle::window_number` (for example macOS `CGWindowID`), when applicable.
    pub window_number: Option<u32>,
}

impl ScreenSourceInfo {
    /// Constructs a normalized [`ScreenSourceInfo`].
    pub fn new(
        id: impl Into<String>,
        kind: ScreenSourceKind,
        title: impl Into<String>,
        app_name: Option<String>,
        size_px: [u32; 2],
    ) -> Self {
        let id = clean_string(&id.into());
        let app_name = app_name
            .map(|name| clean_string(&name))
            .filter(|name| !name.is_empty());
        let cleaned_title = clean_string(&title.into());
        let title = if !cleaned_title.is_empty() {
            cleaned_title
        } else if let Some(ref app) = app_name {
            app.clone()
        } else {
            id.clone()
        };
        Self {
            id,
            kind,
            title,
            app_name,
            size_px,
            window_number: None,
        }
    }

    /// Attaches a platform window number (builder style).
    #[must_use]
    pub fn with_window_number(mut self, window_number: u32) -> Self {
        self.window_number = Some(window_number);
        self
    }

    /// Stable platform source identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether this source is a display or a window.
    pub fn kind(&self) -> ScreenSourceKind {
        self.kind
    }

    /// Human-readable display or window title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Owning application name, if reported.
    pub fn app_name(&self) -> Option<&str> {
        self.app_name.as_deref()
    }

    /// Source dimensions `[width, height]` in pixels.
    pub fn size_px(&self) -> [u32; 2] {
        self.size_px
    }

    /// Platform window number, if this entry is a window with a known ID.
    pub fn window_number(&self) -> Option<u32> {
        self.window_number
    }
}

/// Filter options passed to [`ScreenSource::list`](super::ScreenSource::list).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ScreenListOptions {
    /// Include displays (default `true`).
    pub include_displays: bool,
    /// Include application windows (default `true`).
    pub include_windows: bool,
    /// Exclude windows owned by the current process (default `true`).
    pub exclude_self: bool,
    /// Explicit platform window numbers to omit from the returned list.
    pub exclude_window_numbers: Vec<u32>,
    /// Exclude desktop-level elements such as wallpaper and desktop icons (default `true`).
    pub exclude_desktop_windows: bool,
    /// Only include windows currently visible on screen (default `true`).
    pub on_screen_only: bool,
}

impl Default for ScreenListOptions {
    fn default() -> Self {
        Self {
            include_displays: true,
            include_windows: true,
            exclude_self: true,
            exclude_window_numbers: Vec::new(),
            exclude_desktop_windows: true,
            on_screen_only: true,
        }
    }
}

impl ScreenListOptions {
    /// Creates default listing options (on-screen displays and windows, excluding self and
    /// desktop elements).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets whether displays are included.
    #[must_use]
    pub fn include_displays(mut self, include: bool) -> Self {
        self.include_displays = include;
        self
    }

    /// Sets whether application windows are included.
    #[must_use]
    pub fn include_windows(mut self, include: bool) -> Self {
        self.include_windows = include;
        self
    }

    /// Sets whether windows belonging to the current process are excluded.
    #[must_use]
    pub fn exclude_self(mut self, exclude: bool) -> Self {
        self.exclude_self = exclude;
        self
    }

    /// Sets explicit platform window numbers to exclude from the list.
    #[must_use]
    pub fn exclude_window_numbers(mut self, numbers: impl IntoIterator<Item = u32>) -> Self {
        self.exclude_window_numbers = numbers.into_iter().collect();
        self
    }

    /// Sets whether desktop-level elements (wallpaper, desktop icons) are excluded.
    #[must_use]
    pub fn exclude_desktop_windows(mut self, exclude: bool) -> Self {
        self.exclude_desktop_windows = exclude;
        self
    }

    /// Sets whether only currently on-screen windows are included.
    #[must_use]
    pub fn on_screen_only(mut self, on_screen_only: bool) -> Self {
        self.on_screen_only = on_screen_only;
        self
    }
}

/// Which display, window, or native picker dialog [`ScreenCapture::start`](super::ScreenCapture::start) should capture.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ScreenTarget {
    /// Capture a specific source returned by [`ScreenSource::list`](super::ScreenSource::list).
    Source(String),
    /// Prompt the OS or browser's native picker dialog (used on
    /// [`ScreenPickerKind::SystemOwned`] platforms).
    SystemPicker,
}

impl ScreenTarget {
    /// Creates a [`ScreenTarget::Source`] for `id`.
    pub fn source(id: impl Into<String>) -> Self {
        Self::Source(id.into())
    }

    /// Creates a [`ScreenTarget::SystemPicker`] target.
    pub const fn system_picker() -> Self {
        Self::SystemPicker
    }
}

/// Capture configuration passed to [`ScreenCapture::start`](super::ScreenCapture::start).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ScreenCaptureConfig {
    /// Target frame rate in frames per second (`1..=240`, default `30`).
    pub fps: u32,
    /// Whether the pointer cursor is rendered into captured frames (default `true`).
    pub show_cursor: bool,
    /// Exclude windows owned by the current process (or the current browser tab on web) when
    /// capturing a display (default `true`).
    pub exclude_self: bool,
    /// Explicit platform window numbers (from `window_number()`) to exclude from display captures.
    pub exclude_window_numbers: Vec<u32>,
}

impl Default for ScreenCaptureConfig {
    fn default() -> Self {
        Self {
            fps: Self::DEFAULT_FPS,
            show_cursor: true,
            exclude_self: true,
            exclude_window_numbers: Vec::new(),
        }
    }
}

impl ScreenCaptureConfig {
    /// Default capture frame rate in frames per second.
    pub const DEFAULT_FPS: u32 = 30;
    /// Maximum accepted capture frame rate in frames per second.
    pub const MAX_FPS: u32 = 240;

    /// Creates a default capture configuration (`30` fps, cursor visible, self excluded).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the target frame rate in frames per second (`1..=240`).
    #[must_use]
    pub fn fps(mut self, fps: u32) -> Self {
        self.fps = fps;
        self
    }

    /// Sets whether the pointer cursor is captured.
    #[must_use]
    pub fn show_cursor(mut self, show_cursor: bool) -> Self {
        self.show_cursor = show_cursor;
        self
    }

    /// Sets whether windows belonging to the current process are excluded.
    #[must_use]
    pub fn exclude_self(mut self, exclude_self: bool) -> Self {
        self.exclude_self = exclude_self;
        self
    }

    /// Appends a single platform window number to exclude from display captures.
    #[must_use]
    pub fn exclude_window_number(mut self, window_number: u32) -> Self {
        self.exclude_window_numbers.push(window_number);
        self
    }

    /// Replaces the list of explicit platform window numbers to exclude from display captures.
    #[must_use]
    pub fn exclude_window_numbers(mut self, numbers: impl IntoIterator<Item = u32>) -> Self {
        self.exclude_window_numbers = numbers.into_iter().collect();
        self
    }

    /// Validates that configuration values fall within supported bounds.
    pub fn validate(&self) -> Result<(), ScreenCaptureError> {
        if self.fps == 0 || self.fps > Self::MAX_FPS {
            return Err(ScreenCaptureError::InvalidConfig(format!(
                "fps must be between 1 and {}, got {}",
                Self::MAX_FPS,
                self.fps
            )));
        }
        Ok(())
    }
}

/// Structured error returned by [`ScreenCapture::start`](super::ScreenCapture::start) or reported via
/// [`ScreenCapture::last_error`](super::ScreenCapture::last_error).
///
/// Formatted messages are lowercase with no trailing period, matching
/// [`RecorderError`](crate::RecorderError).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScreenCaptureError {
    /// Capture configuration or target is invalid (for example `fps == 0` or an empty source ID).
    InvalidConfig(String),
    /// Screen-recording access was denied or restricted by the user or operating system.
    PermissionDenied(String),
    /// The user dismissed the OS or browser picker, or stopped sharing via system UI.
    Cancelled(String),
    /// The requested display or window ID was not found or is no longer shareable.
    SourceNotFound(String),
    /// Screen capture or the requested target mode is not supported on this platform or feature set.
    Unsupported(String),
    /// Starting or running the platform screen-capture backend failed.
    Backend(String),
}

impl ScreenCaptureError {
    /// Lowercase diagnostic message without a trailing period.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::InvalidConfig(msg)
            | Self::PermissionDenied(msg)
            | Self::Cancelled(msg)
            | Self::SourceNotFound(msg)
            | Self::Unsupported(msg)
            | Self::Backend(msg) => msg,
        }
    }
}

impl fmt::Display for ScreenCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ScreenCaptureError {}

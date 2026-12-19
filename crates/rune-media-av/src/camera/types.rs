//! Core configuration, device metadata, and error types for camera discovery and live capture.

#![forbid(unsafe_code)]

use super::clean_device_string;
use std::fmt;

/// Physical mounting position of a camera relative to the host device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CameraPosition {
    /// Faces the user (for example, a built-in laptop webcam or phone front camera).
    Front,
    /// Faces away from the user (for example, a phone or tablet rear camera).
    Back,
    /// Externally connected camera (for example, USB or continuity camera).
    External,
    /// Mounting position is unspecified or not reported by the platform.
    #[default]
    Unknown,
}

/// Description of an available video capture (camera) device.
///
/// ```
/// use rune_media_av::{CameraDevice, CameraPosition};
///
/// let cam = CameraDevice::new("cam-0", "Built-in Camera", true, CameraPosition::Front);
/// assert_eq!(cam.id(), "cam-0");
/// assert_eq!(cam.name(), "Built-in Camera");
/// assert!(cam.is_default());
/// assert_eq!(cam.position(), CameraPosition::Front);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CameraDevice {
    /// Stable platform device identifier.
    pub id: String,
    /// Human-readable display name shown in device pickers.
    pub name: String,
    /// Whether this device is currently the default camera.
    pub is_default: bool,
    /// Physical mounting position of the camera, when reported by the platform.
    pub position: CameraPosition,
}

impl CameraDevice {
    /// Constructs a normalized [`CameraDevice`] descriptor.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        is_default: bool,
        position: CameraPosition,
    ) -> Self {
        let id = clean_device_string(&id.into());
        let cleaned_name = clean_device_string(&name.into());
        let name = if cleaned_name.is_empty() {
            id.clone()
        } else {
            cleaned_name
        };
        Self {
            id,
            name,
            is_default,
            position,
        }
    }

    /// Stable platform device identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Human-readable device display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this device is currently the default camera.
    pub fn is_default(&self) -> bool {
        self.is_default
    }

    /// Physical mounting position of the camera.
    pub fn position(&self) -> CameraPosition {
        self.position
    }
}

/// Capture configuration passed to [`Camera::start`](super::Camera::start).
///
/// Omitted fields (`None`) let the platform backend pick its default camera, resolution, and
/// frame rate.
///
/// ```
/// use rune_media_av::CameraConfig;
///
/// let cfg = CameraConfig::new().device_id("cam-0").size(1280, 720).fps(30);
/// assert_eq!(cfg.device_id.as_deref(), Some("cam-0"));
/// assert_eq!(cfg.width, Some(1280));
/// assert_eq!(cfg.height, Some(720));
/// assert_eq!(cfg.fps, Some(30));
/// assert!(cfg.validate().is_ok());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CameraConfig {
    /// Preferred camera device ID from [`Camera::devices`](super::Camera::devices). `None`
    /// selects the platform's default camera (or the first available camera when none is marked
    /// default).
    pub device_id: Option<String>,
    /// Preferred capture width in pixels (`1..=16384`). `None` uses the backend default.
    pub width: Option<u32>,
    /// Preferred capture height in pixels (`1..=16384`). `None` uses the backend default.
    pub height: Option<u32>,
    /// Preferred frame rate in frames per second (`1..=240`). `None` uses the backend default.
    pub fps: Option<u32>,
}

impl CameraConfig {
    /// Maximum accepted capture width or height in pixels, matching [`crate::NativeSurface`].
    pub const MAX_DIMENSION: u32 = 16_384;
    /// Maximum accepted capture frame rate in frames per second.
    pub const MAX_FPS: u32 = 240;

    /// Creates a default camera configuration with all fields unset (`None`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects a specific camera device ID (builder style).
    #[must_use]
    pub fn device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    /// Sets the preferred capture width in pixels (`1..=16384`, builder style).
    #[must_use]
    pub fn width(mut self, width: u32) -> Self {
        self.width = Some(width);
        self
    }

    /// Sets the preferred capture height in pixels (`1..=16384`, builder style).
    #[must_use]
    pub fn height(mut self, height: u32) -> Self {
        self.height = Some(height);
        self
    }

    /// Sets both preferred capture width and height in pixels (`1..=16384`, builder style).
    #[must_use]
    pub fn size(mut self, width: u32, height: u32) -> Self {
        self.width = Some(width);
        self.height = Some(height);
        self
    }

    /// Sets the preferred frame rate in frames per second (`1..=240`, builder style).
    #[must_use]
    pub fn fps(mut self, fps: u32) -> Self {
        self.fps = Some(fps);
        self
    }

    /// Validates that specified configuration values fall within supported bounds.
    pub fn validate(&self) -> Result<(), CameraError> {
        if let Some(ref id) = self.device_id
            && clean_device_string(id).is_empty()
        {
            return Err(CameraError::InvalidConfig(
                "camera device id must not be empty".into(),
            ));
        }
        if let Some(width) = self.width
            && (width == 0 || width > Self::MAX_DIMENSION)
        {
            return Err(CameraError::InvalidConfig(format!(
                "camera width must be between 1 and {}, got {width}",
                Self::MAX_DIMENSION
            )));
        }
        if let Some(height) = self.height
            && (height == 0 || height > Self::MAX_DIMENSION)
        {
            return Err(CameraError::InvalidConfig(format!(
                "camera height must be between 1 and {}, got {height}",
                Self::MAX_DIMENSION
            )));
        }
        if let Some(fps) = self.fps
            && (fps == 0 || fps > Self::MAX_FPS)
        {
            return Err(CameraError::InvalidConfig(format!(
                "camera fps must be between 1 and {}, got {fps}",
                Self::MAX_FPS
            )));
        }
        Ok(())
    }
}

/// Structured error returned by [`Camera::start`](super::Camera::start) or reported via
/// [`Camera::last_error`](super::Camera::last_error).
///
/// Formatted messages are lowercase with no trailing period, matching
/// [`RecorderError`](crate::RecorderError) and [`ScreenCaptureError`](crate::ScreenCaptureError).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CameraError {
    /// Capture configuration or device ID is invalid (for example `fps == 0` or a blank ID), or
    /// the browser rejected the requested constraints.
    InvalidConfig(String),
    /// Camera access was denied or restricted, not yet granted, or the Apple bundle lacks a
    /// non-empty `NSCameraUsageDescription`.
    PermissionDenied(String),
    /// No camera is connected, or the requested device ID was not found or disconnected.
    DeviceNotFound(String),
    /// The camera is already in use by another session or application.
    Busy(String),
    /// Live camera capture is not supported on this platform or feature set.
    Unsupported(String),
    /// Starting or running the platform camera backend failed.
    Backend(String),
}

impl CameraError {
    /// Diagnostic message without a trailing period.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::InvalidConfig(msg)
            | Self::PermissionDenied(msg)
            | Self::DeviceNotFound(msg)
            | Self::Busy(msg)
            | Self::Unsupported(msg)
            | Self::Backend(msg) => msg,
        }
    }
}

impl fmt::Display for CameraError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CameraError {}

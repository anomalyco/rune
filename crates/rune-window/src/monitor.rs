//! Monitor and fullscreen video mode descriptors.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::dpi::{PhysicalPosition, PhysicalSize};

/// Platform-native monitor identifier stored inside [`MonitorInfo`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MonitorNativeId {
    /// Fallback or synthetic monitor identifier.
    Unknown(u64),
    /// macOS `CGDirectDisplayID`.
    MacOS { display_id: u32 },
    /// Win32 `HMONITOR` handle and device name (e.g. `\\.\DISPLAY1`).
    Windows { hmonitor: isize, device_name: String },
    /// Wayland `wl_output` global registry name.
    Wayland(u32),
    /// X11 RandR CRTC identifier.
    X11(u32),
    /// Browser screen identifier.
    Web(u32),
}

impl Default for MonitorNativeId {
    fn default() -> Self {
        Self::Unknown(0)
    }
}

/// Pure-data description of a fullscreen video mode supported by a monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VideoModeInfo {
    /// Resolution in physical pixels.
    pub size: PhysicalSize<u32>,
    /// Bits per pixel (commonly 24 or 32).
    pub bit_depth: u16,
    /// Refresh rate in millihertz (e.g. 60,000 for 60 Hz).
    pub refresh_rate_millihertz: u32,
}

/// Pure-data snapshot of an OS monitor populated by platform backends.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    /// Human-readable display name, if available.
    pub name: Option<String>,
    /// Monitor resolution in physical pixels.
    pub size: PhysicalSize<u32>,
    /// Top-left position in the virtual desktop coordinate space (physical pixels).
    pub position: PhysicalPosition<i32>,
    /// DPI scale factor (`> 0.0`, finite).
    pub scale_factor: f64,
    /// Active refresh rate in millihertz, if known.
    pub refresh_rate_millihertz: Option<u32>,
    /// Platform-specific native identifier.
    pub native_id: MonitorNativeId,
    /// Supported exclusive fullscreen video modes.
    pub video_modes: Vec<VideoModeInfo>,
}

impl MonitorInfo {
    fn cmp_key(
        &self,
    ) -> (
        &MonitorNativeId,
        &Option<String>,
        PhysicalPosition<i32>,
        PhysicalSize<u32>,
        u64,
        Option<u32>,
        &[VideoModeInfo],
    ) {
        (
            &self.native_id,
            &self.name,
            self.position,
            self.size,
            self.scale_factor.to_bits(),
            self.refresh_rate_millihertz,
            &self.video_modes,
        )
    }
}

impl PartialEq for MonitorInfo {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_key() == other.cmp_key()
    }
}

impl Eq for MonitorInfo {}

impl PartialOrd for MonitorInfo {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MonitorInfo {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_key().cmp(&other.cmp_key())
    }
}

impl Hash for MonitorInfo {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.cmp_key().hash(state);
    }
}

/// Handle to an OS monitor backed by shared [`MonitorInfo`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonitorHandle {
    info: Arc<MonitorInfo>,
}

impl MonitorHandle {
    /// Creates a [`MonitorHandle`] from backend-supplied [`MonitorInfo`].
    #[inline]
    pub fn new(info: MonitorInfo) -> Self {
        Self { info: Arc::new(info) }
    }

    /// Returns the underlying pure-data [`MonitorInfo`].
    #[inline]
    pub fn info(&self) -> &MonitorInfo {
        &self.info
    }

    /// Returns a human-readable name for the monitor, if available.
    #[inline]
    pub fn name(&self) -> Option<String> {
        self.info.name.clone()
    }

    /// Returns the monitor's resolution in physical pixels.
    #[inline]
    pub fn size(&self) -> PhysicalSize<u32> {
        self.info.size
    }

    /// Returns the monitor's top-left corner in physical desktop coordinates.
    #[inline]
    pub fn position(&self) -> PhysicalPosition<i32> {
        self.info.position
    }

    /// Returns the monitor's refresh rate in millihertz, if known.
    #[inline]
    pub fn refresh_rate_millihertz(&self) -> Option<u32> {
        self.info.refresh_rate_millihertz
    }

    /// Returns the monitor's DPI scale factor.
    #[inline]
    pub fn scale_factor(&self) -> f64 {
        self.info.scale_factor
    }

    /// Returns an iterator over all fullscreen video modes supported by this monitor.
    #[inline]
    pub fn video_modes(&self) -> impl Iterator<Item = VideoModeHandle> + '_ {
        self.info.video_modes.iter().copied().map(|info| VideoModeHandle {
            monitor: self.clone(),
            info,
        })
    }

    /// Returns the platform-native monitor identifier.
    #[inline]
    pub fn native_id_info(&self) -> &MonitorNativeId {
        &self.info.native_id
    }
}

/// Describes a fullscreen video mode on a specific [`MonitorHandle`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VideoModeHandle {
    monitor: MonitorHandle,
    info: VideoModeInfo,
}

impl VideoModeHandle {
    /// Creates a [`VideoModeHandle`] associated with `monitor`.
    #[inline]
    pub fn new(monitor: MonitorHandle, info: VideoModeInfo) -> Self {
        Self { monitor, info }
    }

    /// Returns the resolution of this video mode in physical pixels.
    #[inline]
    pub const fn size(&self) -> PhysicalSize<u32> {
        self.info.size
    }

    /// Returns the bit depth of this video mode.
    #[inline]
    pub const fn bit_depth(&self) -> u16 {
        self.info.bit_depth
    }

    /// Returns the refresh rate of this video mode in millihertz.
    #[inline]
    pub const fn refresh_rate_millihertz(&self) -> u32 {
        self.info.refresh_rate_millihertz
    }

    /// Returns the monitor that owns this video mode.
    #[inline]
    pub fn monitor(&self) -> MonitorHandle {
        self.monitor.clone()
    }
}

impl PartialOrd for VideoModeHandle {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for VideoModeHandle {
    fn cmp(&self, other: &Self) -> Ordering {
        self.monitor.cmp(&other.monitor).then(
            self.size()
                .cmp(&other.size())
                .then(
                    self.refresh_rate_millihertz()
                        .cmp(&other.refresh_rate_millihertz())
                        .then(self.bit_depth().cmp(&other.bit_depth())),
                )
                .reverse(),
        )
    }
}

impl fmt::Display for VideoModeHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}x{} @ {} mHz ({} bpp)",
            self.size().width,
            self.size().height,
            self.refresh_rate_millihertz(),
            self.bit_depth()
        )
    }
}
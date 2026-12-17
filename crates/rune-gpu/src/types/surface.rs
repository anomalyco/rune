//! Surface configuration, color space, HDR display info, and window handle types matching
//! `wgpu` / `wgpu-types` 30.0.1.

use core::fmt;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

use super::{SurfaceColorSpaces, TextureFormat, TextureUsages, WasmNotSendSync};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum PresentMode {
    AutoVsync = 0,
    AutoNoVsync = 1,
    #[default]
    Fifo = 2,
    FifoRelaxed = 3,
    Immediate = 4,
    Mailbox = 5,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositeAlphaMode {
    #[default]
    Auto = 0,
    Opaque = 1,
    PreMultiplied = 2,
    PostMultiplied = 3,
    Inherit = 4,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum SurfaceColorSpace {
    #[default]
    Auto = 0,
    Srgb = 1,
    ExtendedSrgbLinear = 2,
    DisplayP3 = 3,
    Bt2100Pq = 4,
    Bt2100Hlg = 5,
    ExtendedSrgb = 6,
    ExtendedDisplayP3 = 7,
}

impl SurfaceColorSpace {
    #[must_use]
    pub const fn to_color_spaces(self) -> Option<SurfaceColorSpaces> {
        match self {
            Self::Auto => None,
            Self::Srgb => Some(SurfaceColorSpaces::SRGB),
            Self::ExtendedSrgbLinear => Some(SurfaceColorSpaces::EXTENDED_SRGB_LINEAR),
            Self::DisplayP3 => Some(SurfaceColorSpaces::DISPLAY_P3),
            Self::Bt2100Pq => Some(SurfaceColorSpaces::BT2100_PQ),
            Self::Bt2100Hlg => Some(SurfaceColorSpaces::BT2100_HLG),
            Self::ExtendedSrgb => Some(SurfaceColorSpaces::EXTENDED_SRGB),
            Self::ExtendedDisplayP3 => Some(SurfaceColorSpaces::EXTENDED_DISPLAY_P3),
        }
    }

    #[must_use]
    pub const fn is_hdr(self) -> bool {
        matches!(
            self,
            Self::ExtendedSrgbLinear
                | Self::ExtendedSrgb
                | Self::ExtendedDisplayP3
                | Self::Bt2100Pq
                | Self::Bt2100Hlg
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceFormatCapabilities {
    pub format: TextureFormat,
    pub color_spaces: SurfaceColorSpaces,
}

#[derive(Debug)]
pub struct SurfaceCapabilities {
    pub formats: Vec<TextureFormat>,
    pub format_capabilities: Vec<SurfaceFormatCapabilities>,
    pub present_modes: Vec<PresentMode>,
    pub alpha_modes: Vec<CompositeAlphaMode>,
    pub usages: TextureUsages,
}

impl SurfaceCapabilities {
    #[must_use]
    pub fn color_spaces(&self, format: TextureFormat) -> SurfaceColorSpaces {
        self.format_capabilities
            .iter()
            .filter(|fc| fc.format == format)
            .fold(SurfaceColorSpaces::empty(), |acc, fc| acc | fc.color_spaces)
    }
}

impl Default for SurfaceCapabilities {
    fn default() -> Self {
        Self {
            formats: Vec::new(),
            format_capabilities: Vec::new(),
            present_modes: Vec::new(),
            alpha_modes: vec![CompositeAlphaMode::Opaque],
            usages: TextureUsages::RENDER_ATTACHMENT,
        }
    }
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceConfiguration<V = Vec<TextureFormat>> {
    pub usage: TextureUsages,
    pub format: TextureFormat,
    pub color_space: SurfaceColorSpace,
    pub width: u32,
    pub height: u32,
    pub present_mode: PresentMode,
    pub desired_maximum_frame_latency: u32,
    pub alpha_mode: CompositeAlphaMode,
    pub view_formats: V,
}

impl<V: Clone> SurfaceConfiguration<V> {
    pub fn map_view_formats<'a, M>(
        &'a self,
        fun: impl FnOnce(&'a V) -> M,
    ) -> SurfaceConfiguration<M> {
        SurfaceConfiguration {
            usage: self.usage,
            format: self.format,
            color_space: self.color_space,
            width: self.width,
            height: self.height,
            present_mode: self.present_mode,
            desired_maximum_frame_latency: self.desired_maximum_frame_latency,
            alpha_mode: self.alpha_mode,
            view_formats: fun(&self.view_formats),
        }
    }
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum SurfaceStatus {
    Good,
    Suboptimal,
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayHdrInfo {
    pub luminance: Option<DisplayLuminance>,
    pub headroom: Option<DisplayHeadroom>,
    pub chromaticity: Option<DisplayChromaticity>,
    pub coarse: Option<DisplayCoarseRange>,
    pub bits_per_color: Option<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayLuminance {
    pub max_nits: Option<f32>,
    pub max_full_frame_nits: Option<f32>,
    pub min_nits: Option<f32>,
    pub sdr_white_nits: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayHeadroom {
    pub current: Option<f32>,
    pub potential: Option<f32>,
    pub reference: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayChromaticity {
    pub red: Option<[f32; 2]>,
    pub green: Option<[f32; 2]>,
    pub blue: Option<[f32; 2]>,
    pub white: Option<[f32; 2]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayCoarseRange {
    pub high_dynamic_range: Option<bool>,
    pub gamut: Option<DisplayGamut>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DisplayGamut {
    Srgb,
    DisplayP3,
    Rec2020,
}

impl DisplayHdrInfo {
    #[must_use]
    pub fn tone_map_headroom(&self) -> Option<f32> {
        if let Some(h) = self
            .headroom
            .and_then(|h| h.current)
            .filter(|&h| h.is_finite() && h > 0.0)
        {
            return Some(h);
        }
        if self.coarse.and_then(|c| c.high_dynamic_range) == Some(false) {
            return Some(1.0);
        }
        if let Some((max, sdr)) = self
            .luminance
            .and_then(|l| l.max_nits.zip(l.sdr_white_nits))
            .filter(|&(max, sdr)| max > 0.0 && sdr > 0.0 && max.is_finite() && sdr.is_finite())
        {
            let ratio = max / sdr;
            if ratio.is_finite() && ratio > 0.0 {
                return Some(ratio);
            }
        }
        None
    }
}

pub trait WindowHandle: HasWindowHandle + WasmNotSendSync {}
impl<T: HasWindowHandle + WasmNotSendSync> WindowHandle for T {}

pub trait DisplayAndWindowHandle: WindowHandle + HasDisplayHandle {}
impl<T: WindowHandle + HasDisplayHandle> DisplayAndWindowHandle for T {}

#[non_exhaustive]
pub enum SurfaceTarget<'window> {
    DisplayAndWindow(Box<dyn DisplayAndWindowHandle + 'window>),
    Window(Box<dyn WindowHandle + 'window>),
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    Canvas(web_sys::HtmlCanvasElement),
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    OffscreenCanvas(web_sys::OffscreenCanvas),
}

impl<'window> SurfaceTarget<'window> {
    pub fn from_window_without_display(window: impl WindowHandle + 'window) -> Self {
        Self::Window(Box::new(window))
    }
}

impl<'window, T> From<T> for SurfaceTarget<'window>
where
    T: DisplayAndWindowHandle + 'window,
{
    fn from(window: T) -> Self {
        Self::DisplayAndWindow(Box::new(window))
    }
}

#[non_exhaustive]
#[derive(Debug)]
pub enum SurfaceTargetUnsafe {
    RawHandle {
        raw_display_handle: Option<RawDisplayHandle>,
        raw_window_handle: RawWindowHandle,
    },
    #[cfg(target_os = "windows")]
    CompositionVisual(*mut core::ffi::c_void),
    #[cfg(target_vendor = "apple")]
    CoreAnimationLayer(*mut core::ffi::c_void),
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CreateSurfaceError {
    pub message: String,
}

impl CreateSurfaceError {
    pub fn from_message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CreateSurfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for CreateSurfaceError {}

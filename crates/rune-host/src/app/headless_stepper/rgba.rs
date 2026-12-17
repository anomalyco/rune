//! Uncompressed raw RGBA pixel buffers and configuration types for [`super::HeadlessStepper`].

use std::io::Write;

use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};

use super::SETTLE_PASSES;
use crate::app::args::Shutter;

/// Uncompressed raw sRGB RGBA8 pixel buffer read back directly from an offscreen GPU target
/// without PNG or JPEG compression overhead.
///
/// Pixels are tightly packed (`width * height * 4` bytes, row-major from top-left, straight alpha)
/// and can be piped directly into `ffmpeg -f rawvideo -pix_fmt rgba` or compared byte-for-byte in
/// golden pixel tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaFrame {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Tightly packed row-major straight sRGB RGBA8 pixel bytes (`width * height * 4`).
    pub bytes: Vec<u8>,
}

impl RgbaFrame {
    /// Wraps raw RGBA8 bytes with their physical dimensions `(width, height)`.
    pub fn new(width: u32, height: u32, bytes: Vec<u8>) -> Self {
        Self { width, height, bytes }
    }

    /// Physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Expected byte length (`width * height * 4`) for a tightly packed RGBA8 buffer.
    #[inline]
    pub const fn expected_byte_len(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }

    /// Returns the `[r, g, b, a]` byte tuple at physical pixel `(x, y)`, or `None` when out of
    /// bounds or the buffer is shorter than expected.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        let end = idx.checked_add(4)?;
        let slice = self.bytes.get(idx..end)?;
        Some([slice[0], slice[1], slice[2], slice[3]])
    }

    /// Returns row `y` as a byte slice of length `width * 4`, or `None` when out of bounds.
    pub fn row(&self, y: u32) -> Option<&[u8]> {
        if y >= self.height {
            return None;
        }
        let stride = (self.width as usize).checked_mul(4)?;
        let start = (y as usize).checked_mul(stride)?;
        let end = start.checked_add(stride)?;
        self.bytes.get(start..end)
    }

    /// Writes the raw uncompressed RGBA8 bytes directly to `writer` (for example a pipe to
    /// `ffmpeg` or a raw frame file).
    pub fn write_raw(&self, writer: &mut impl Write) -> std::io::Result<()> {
        writer.write_all(&self.bytes)
    }

    /// Decodes straight sRGB RGBA8 bytes to linear-light `f32` RGBA channels
    /// (`width * height * 4` floats in `[0.0, 1.0]`).
    pub fn to_linear_f32(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.bytes.len());
        for px in self.bytes.as_chunks::<4>().0 {
            out.push(crate::color::srgb_decode(f32::from(px[0]) / 255.0));
            out.push(crate::color::srgb_decode(f32::from(px[1]) / 255.0));
            out.push(crate::color::srgb_decode(f32::from(px[2]) / 255.0));
            out.push(f32::from(px[3]) / 255.0);
        }
        out
    }
}

/// Uncompressed linear-light RGBA pixel buffer read back from an offscreen GPU target.
///
/// When created from [`HeadlessPixelFormat::LinearRgba16F`], `raw_bytes` holds the native 8 B/px
/// `Rgba16Float` texture readback and `rgba` holds the decoded linear extended-sRGB `f32` channels
/// preserving wide-gamut Display P3 and HDR values unclamped. For 8-bit targets, `rgba` decodes
/// the sRGB channels to linear `[0.0, 1.0]`.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearRgbaFrame {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Tightly packed row-major linear-light RGBA `f32` channels (`width * height * 4` floats).
    pub rgba: Vec<f32>,
    /// Uncompressed raw GPU texture readback bytes in [`Self::format`].
    pub raw_bytes: Vec<u8>,
    /// GPU texture format of [`Self::raw_bytes`].
    pub format: rune_gpu::TextureFormat,
}

impl LinearRgbaFrame {
    /// Physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns the linear `[r, g, b, a]` `f32` tuple at physical pixel `(x, y)`, or `None` when
    /// out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        let end = idx.checked_add(4)?;
        let slice = self.rgba.get(idx..end)?;
        Some([slice[0], slice[1], slice[2], slice[3]])
    }

    /// Writes the raw GPU texture readback bytes directly to `writer`.
    pub fn write_raw(&self, writer: &mut impl Write) -> std::io::Result<()> {
        writer.write_all(&self.raw_bytes)
    }
}

/// Offscreen render target format and blending space for [`super::HeadlessStepper`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeadlessPixelFormat {
    /// 8-bit sRGB RGBA (`Rgba8Unorm`, 4 B/px) with Rune's default sRGB-encoded blending.
    #[default]
    SrgbRgba8,
    /// 8-bit sRGB-encoded RGBA (`Rgba8UnormSrgb`, 4 B/px) rendered with linear-light blending.
    LinearBlendSrgbRgba8,
    /// 16-bit half-float linear extended-sRGB RGBA (`Rgba16Float`, 8 B/px), preserving wide-gamut
    /// Display P3 and HDR colors unclamped.
    LinearRgba16F,
}

impl HeadlessPixelFormat {
    /// Underlying [`wgpu::TextureFormat`] for the offscreen render target.
    #[inline]
    pub const fn texture_format(self) -> rune_gpu::TextureFormat {
        match self {
            Self::SrgbRgba8 => OFFSCREEN_FORMAT,
            Self::LinearBlendSrgbRgba8 => OFFSCREEN_FORMAT_LINEAR,
            Self::LinearRgba16F => rune_gpu::TextureFormat::Rgba16Float,
        }
    }

    /// Whether Rune blends in encoded sRGB space (`true`) or linear light (`false`).
    #[inline]
    pub const fn srgb_blend(self) -> bool {
        matches!(self, Self::SrgbRgba8)
    }
}

/// Configuration for [`super::HeadlessStepper`].
#[derive(Clone, Debug, PartialEq)]
pub struct HeadlessStepperConfig {
    /// Logical viewport size in points `(width, height)`. `None` uses `AppSpec::size`.
    pub size: Option<(f32, f32)>,
    /// Device scale factor (physical pixels per point). Defaults to `1.0`.
    pub scale: f32,
    /// Fixed virtual frame rate in frames per second used by `step_frame`, `seek_to_frame`, and
    /// `seek_to_time`. Defaults to `60.0`.
    pub fps: f64,
    /// Dark theme (`Env::dark`). Defaults to `true`.
    pub dark: bool,
    /// Optional named scene from `AppSpec::scenes` applied to the initial state.
    pub scene: Option<String>,
    /// Whether the offscreen target composites with transparent straight alpha. Defaults to
    /// `false`.
    pub transparent: bool,
    /// Offscreen render target pixel format and blending mode. Defaults to
    /// [`HeadlessPixelFormat::SrgbRgba8`].
    pub pixel_format: HeadlessPixelFormat,
    /// Bound on extra zero-dt layout-callback settle passes per stepped frame. Defaults to `3`.
    pub settle_passes: usize,
    /// Whether to invoke `App::on_ready` once after frame 0 completes. Defaults to `false`.
    pub run_on_ready: bool,
    /// Whether to record hardware GPU timestamp queries when supported by the device. Defaults
    /// to `true`.
    ///
    /// Default UI frames use render-pass timestamps (`wgpu::Features::TIMESTAMP_QUERY`). Frames
    /// drawn by a custom [`Compositor`](crate::Compositor) bracket `Compositor::render` with
    /// encoder-level timestamps and require both `wgpu::Features::TIMESTAMP_QUERY` and
    /// `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS` (requested automatically by
    /// [`HeadlessStepper::new`](super::HeadlessStepper::new) when supported by the adapter;
    /// otherwise [`PassTimings::gpu_ms`](super::timings::PassTimings::gpu_ms) degrades cleanly to `None`).
    pub gpu_timestamps: bool,
    /// Optional temporal supersampling (motion blur) shutter settings (`1..=64` subframes per
    /// captured frame, angle in `(0.0, 360.0]` degrees). `None` or `samples == 1` disables
    /// supersampling with zero overhead.
    pub shutter: Option<Shutter>,
}

impl Default for HeadlessStepperConfig {
    fn default() -> Self {
        Self {
            size: None,
            scale: 1.0,
            fps: 60.0,
            dark: true,
            scene: None,
            transparent: false,
            pixel_format: HeadlessPixelFormat::SrgbRgba8,
            settle_passes: SETTLE_PASSES,
            run_on_ready: false,
            gpu_timestamps: true,
            shutter: None,
        }
    }
}

impl HeadlessStepperConfig {
    /// Sets the logical viewport size in points.
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = Some((width, height));
        self
    }

    /// Sets the device scale factor (physical pixels per point).
    pub fn scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }

    /// Sets the fixed virtual frame rate in frames per second.
    pub fn fps(mut self, fps: f64) -> Self {
        self.fps = fps;
        self
    }

    /// Sets whether dark mode (`Env::dark`) is active.
    pub fn dark(mut self, dark: bool) -> Self {
        self.dark = dark;
        self
    }

    /// Applies the named scene from `AppSpec::scenes` to the initial state.
    pub fn scene(mut self, name: impl Into<String>) -> Self {
        self.scene = Some(name.into());
        self
    }

    /// Enables or disables transparent straight-alpha offscreen composition.
    pub fn transparent(mut self, transparent: bool) -> Self {
        self.transparent = transparent;
        self
    }

    /// Selects the offscreen pixel format and blending space.
    pub fn pixel_format(mut self, format: HeadlessPixelFormat) -> Self {
        self.pixel_format = format;
        self
    }

    /// Sets the maximum number of zero-dt layout settle passes per frame.
    pub fn settle_passes(mut self, passes: usize) -> Self {
        self.settle_passes = passes;
        self
    }

    /// Controls whether `App::on_ready` runs once after frame 0.
    pub fn run_on_ready(mut self, run: bool) -> Self {
        self.run_on_ready = run;
        self
    }

    /// Enables or disables GPU hardware timestamp queries (requiring
    /// `wgpu::Features::TIMESTAMP_QUERY`, plus `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS`
    /// for custom [`Compositor`](crate::Compositor) frames; degrades cleanly to `None` when
    /// unsupported).
    pub fn gpu_timestamps(mut self, enabled: bool) -> Self {
        self.gpu_timestamps = enabled;
        self
    }

    /// Configures temporal supersampling (motion blur) across each captured frame's exposure window.
    pub fn shutter(mut self, shutter: Shutter) -> Self {
        self.shutter = Some(shutter);
        self
    }

    /// Validates that `fps`, `scale`, any explicit `size`, and any `shutter` are valid.
    pub fn validate(&self) -> Result<(), String> {
        if !self.fps.is_finite() || !(1e-4..=100_000.0).contains(&self.fps) {
            return Err(fps_range_err(self.fps));
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(not_finite_positive_err("scale", &self.scale));
        }
        if let Some((w, h)) = self.size
            && (!w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0)
        {
            return Err(not_finite_positive_err("size", &format_args!("({w}, {h})")));
        }
        if let Some(shutter) = self.shutter {
            shutter.validate()?;
        }
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn fps_range_err(got: f64) -> String {
    format!("HeadlessStepperConfig::fps must be finite and in 1e-4..=100000, got {got}")
}

/// One message for every `HeadlessStepperConfig::validate` range failure; `got` keeps each
/// field's own `Display` (`f32` stays `f32`). Outlined off the validation path.
#[cold]
#[inline(never)]
fn not_finite_positive_err(field: &str, got: &dyn std::fmt::Display) -> String {
    format!("HeadlessStepperConfig::{field} must be finite and positive, got {got}")
}

/// Decodes raw offscreen readback bytes from `format` into linear-light `f32` RGBA channels.
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn decode_raw_to_linear_f32(raw: &[u8], format: rune_gpu::TextureFormat) -> Vec<f32> {
    match format {
        rune_gpu::TextureFormat::Rgba16Float => {
            let mut out = Vec::with_capacity((raw.len() / 8) * 4);
            for px in raw.as_chunks::<8>().0 {
                out.push(crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]])));
                out.push(crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]])));
                out.push(crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]])));
                out.push(crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]])));
            }
            out
        }
        rune_gpu::TextureFormat::Rgb10a2Unorm => {
            let mut out = Vec::with_capacity(raw.len());
            for px in raw.as_chunks::<4>().0 {
                let v = u32::from_le_bytes(*px);
                out.push((v & 0x3ff) as f32 / 1023.0);
                out.push(((v >> 10) & 0x3ff) as f32 / 1023.0);
                out.push(((v >> 20) & 0x3ff) as f32 / 1023.0);
                out.push(((v >> 30) & 0x3) as f32 / 3.0);
            }
            out
        }
        rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
            let mut out = Vec::with_capacity(raw.len());
            for px in raw.as_chunks::<4>().0 {
                out.push(crate::color::srgb_decode(f32::from(px[2]) / 255.0));
                out.push(crate::color::srgb_decode(f32::from(px[1]) / 255.0));
                out.push(crate::color::srgb_decode(f32::from(px[0]) / 255.0));
                out.push(f32::from(px[3]) / 255.0);
            }
            out
        }
        _ => {
            let mut out = Vec::with_capacity(raw.len());
            for px in raw.as_chunks::<4>().0 {
                out.push(crate::color::srgb_decode(f32::from(px[0]) / 255.0));
                out.push(crate::color::srgb_decode(f32::from(px[1]) / 255.0));
                out.push(crate::color::srgb_decode(f32::from(px[2]) / 255.0));
                out.push(f32::from(px[3]) / 255.0);
            }
            out
        }
    }
}
//! Wide-color surface blending (`WideColorBlend`), drawable depth (`WideColorDepth`), capability
//! queries, format selection, and live wide-color surface reconfiguration.

/// Blending transfer space for opt-in wide-color surfaces (`App::wide_color(true)`).
///
/// Defaults to [`Self::Linear`] so existing `wide_color(true)` windows keep linear-light
/// compositing (`Rgba16Float` + `ExtendedSrgbLinear`, `srgb_blend = false`). Opt into
/// [`Self::Srgb`] via [`App::wide_color_blend`](crate::App::wide_color_blend) to keep gamma-space
/// sRGB blending matching SDR CSS and Core Animation while preserving out-of-sRGB-gamut Display P3
/// UI colours on surfaces that advertise extended sRGB (`ExtendedSrgb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WideColorBlend {
    /// Extended-range linear sRGB (`EXTENDED_SRGB_LINEAR`, `srgb_blend = false`).
    /// Default for [`App::wide_color(true)`](crate::App::wide_color).
    #[default]
    Linear,
    /// Extended-range gamma-encoded sRGB (`EXTENDED_SRGB`, `srgb_blend = true`) when advertised
    /// by the surface (macOS/iOS Metal and Vulkan drivers exposing
    /// `VK_COLOR_SPACE_EXTENDED_SRGB_NONLINEAR_EXT`), honouring
    /// [`App::srgb_blend`](crate::App::srgb_blend). Falls back to linear wide-color
    /// (`EXTENDED_SRGB_LINEAR`, `srgb_blend = false`) on surfaces that only expose linear wide
    /// color (such as DX12 scRGB), or to standard 8-bit SDR when wide color is unsupported.
    Srgb,
}

/// Drawable storage format for opt-in wide-color surfaces (`App::wide_color(true)`).
///
/// Defaults to [`Self::Float16`] (64-bit half-float `Rgba16Float`, 8 bytes per pixel), which
/// preserves full EDR/HDR headroom and alpha transparency. Opt into [`Self::Compact`] via
/// [`App::wide_color_depth`](crate::App::wide_color_depth),
/// [`WindowSpec::wide_color_depth`](crate::WindowSpec::wide_color_depth), or at runtime via
/// [`Tx::set_wide_color_depth`](crate::Tx::set_wide_color_depth) to halve opaque native Metal
/// drawable memory to 4 bytes per pixel using 10-bit extended-range `BGR10_XR_sRGB` (for
/// [`WideColorBlend::Linear`]) or `BGR10_XR` (for [`WideColorBlend::Srgb`]) on Apple GPUs
/// (`MTLGPUFamily::Apple3+`).
///
/// Transparent windows (including client-side frames requiring surface alpha), non-Metal
/// backends, `GpuBackend::Wgpu`, and older Macs without `BGR10_XR` support keep `Rgba16Float`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WideColorDepth {
    /// 16-bit floating-point RGBA (`Rgba16Float`, 8 bytes per pixel). Default for
    /// [`App::wide_color(true)`](crate::App::wide_color). Supports HDR/EDR luminance above
    /// `1.67×` SDR white and transparent windows.
    #[default]
    Float16,
    /// 10-bit extended-range BGR without alpha (`MTLPixelFormatBGR10_XR_sRGB` for linear blending
    /// or `MTLPixelFormatBGR10_XR` for gamma blending, 4 bytes per pixel) on opaque native Metal
    /// windows (`Apple3+` GPUs). Encoded range `−0.752941..=1.25098` covers Display P3 up to
    /// ~1.67× SDR white in linear light at half the IOSurface footprint. Transparent windows,
    /// non-Metal backends, `GpuBackend::Wgpu`, and older GPUs stay on `Rgba16Float`.
    Compact,
}

//! Compact 4-byte extended-range Metal wide-color (`BGR10_XR*`) pixel format and surface/texture
//! control helpers.

/// Compact 4-byte extended-range Metal pixel format active on an opaque wide-color surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompactWideColorFormat {
    /// `MTLPixelFormatBGR10_XR_sRGB` (555): GPU decodes extended sRGB on read and encodes on
    /// write, preserving linear-light blending (`ExtendedSrgbLinear`).
    Bgr10XrSrgb,
    /// `MTLPixelFormatBGR10_XR` (554): gamma-space extended sRGB blending (`ExtendedSrgb`).
    Bgr10Xr,
}

impl CompactWideColorFormat {
    /// Bytes per pixel for 10-bit packed `BGR10_XR*` drawables (4 bytes, half of `Rgba16Float`).
    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        4
    }

    /// Raw Apple `MTLPixelFormat` ABI discriminant (`555` for `BGR10_XR_sRGB`, `554` for `BGR10_XR`).
    #[inline]
    pub const fn metal_raw_value(self) -> usize {
        match self {
            Self::Bgr10XrSrgb => 555,
            Self::Bgr10Xr => 554,
        }
    }
}

/// Opts a native Apple Metal surface into (or out of) 4-byte extended-range `BGR10_XR*`
/// drawables on the next `Surface::configure`. Returns `true` when `surface` belongs to Rune's
/// native Metal backend, and `false` on other backends (including `GpuBackend::Wgpu`).
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn set_surface_compact_wide_color(surface: &crate::Surface<'_>, compact: bool) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    return crate::metal::set_surface_compact_wide_color(surface, compact);
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Returns the active 4-byte `BGR10_XR*` pixel format configured on `surface`, or `None` when
/// `surface` is using a standard `wgpu::TextureFormat` (including `Rgba16Float`) or a
/// non-native backend.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn surface_compact_wide_color(surface: &crate::Surface<'_>) -> Option<CompactWideColorFormat> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    return crate::metal::surface_compact_wide_color(surface);
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        None
    }
}

/// Returns the active 4-byte `BGR10_XR*` pixel format backing `texture`, or `None` for standard
/// textures and non-native backends.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn texture_compact_wide_color(texture: &crate::Texture) -> Option<CompactWideColorFormat> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    return crate::metal::texture_compact_wide_color(texture);
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        None
    }
}

/// Opts a native Vulkan surface into (or out of) `VK_COLOR_SPACE_PASS_THROUGH_EXT` for
/// extended-range sRGB (`ExtendedSrgbLinear` / `ExtendedSrgb`) swapchains on the next
/// `Surface::configure`, letting the windowing host tag the surface directly (for example via
/// Wayland `wp_color_management_v1`) while keeping `SurfaceConfiguration::color_space` as the
/// semantic encoding. Returns `true` on the native Vulkan backend and `false` elsewhere.
#[cfg_attr(
    not(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop"))),
    allow(unused_variables)
)]
pub fn set_surface_pass_through_color_space(surface: &crate::Surface<'_>, enabled: bool) -> bool {
    #[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
    return surface.with_raw(|s| s.set_pass_through_color_space(enabled)).is_some();
    #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop"))))]
    {
        false
    }
}

//! Pure color-space, EDR headroom, and `CAEDRMetadata` validation rules for Rune's Apple Metal
//! surface (`metal::surface`).
//!
//! Kept free of Objective-C types so every mapping, OS-availability gate, non-finite guard, and
//! HDR metadata check runs deterministically on Linux, Windows, and macOS hosts.

/// Required byte length of an SMPTE ST 2086 mastering display color volume SEI payload for
/// `CAEDRMetadata.HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:`.
pub(crate) const HDR10_DISPLAY_INFO_LEN: usize = 24;

/// Required byte length of a CTA-861.3 content light level information SEI payload for
/// `CAEDRMetadata.HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:`.
pub(crate) const HDR10_CONTENT_INFO_LEN: usize = 4;

/// Required byte length of an ISO/IEC 23008-2 ambient viewing environment SEI payload for
/// `CAEDRMetadata.HLGMetadataWithAmbientViewingEnvironment:`.
pub(crate) const HLG_AMBIENT_VIEWING_ENV_LEN: usize = 8;

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Surface pixel formats advertised by `MetalSurface::get_capabilities`.
pub(crate) const SURFACE_FORMATS: [crate::types::TextureFormat; 4] = [
    crate::types::TextureFormat::Bgra8Unorm,
    crate::types::TextureFormat::Bgra8UnormSrgb,
    crate::types::TextureFormat::Rgba16Float,
    crate::types::TextureFormat::Rgb10a2Unorm,
];

/// Runtime CoreGraphics availability of OS-version-gated color space symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColorSpaceSupport {
    /// Whether `kCGColorSpaceITUR_2100_PQ` and `kCGColorSpaceITUR_2100_HLG` are available
    /// (macOS 11.0+ / iOS 14.0+ / tvOS 14.0+ / visionOS 1.0+ and resolved from CoreGraphics).
    pub bt2100: bool,
    /// Whether `kCGColorSpaceExtendedDisplayP3` resolved from CoreGraphics.
    pub extended_display_p3: bool,
}

/// CoreGraphics color space constant mapped from an explicit `crate::types::SurfaceColorSpace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CgColorSpaceKey {
    Srgb,
    DisplayP3,
    ExtendedSrgbLinear,
    ExtendedSrgb,
    ExtendedDisplayP3,
    Bt2100Pq,
    Bt2100Hlg,
}

impl CgColorSpaceKey {
    /// Exact Apple CoreGraphics symbol name for diagnostics and tests.
    pub(crate) const fn symbol_name(self) -> &'static str {
        match self {
            Self::Srgb => "kCGColorSpaceSRGB",
            Self::DisplayP3 => "kCGColorSpaceDisplayP3",
            Self::ExtendedSrgbLinear => "kCGColorSpaceExtendedLinearSRGB",
            Self::ExtendedSrgb => "kCGColorSpaceExtendedSRGB",
            Self::ExtendedDisplayP3 => "kCGColorSpaceExtendedDisplayP3",
            Self::Bt2100Pq => "kCGColorSpaceITUR_2100_PQ",
            Self::Bt2100Hlg => "kCGColorSpaceITUR_2100_HLG",
        }
    }

    /// Whether the layer must set `wantsExtendedDynamicRangeContent = true`.
    pub(crate) const fn wants_edr(self) -> bool {
        match self {
            Self::ExtendedSrgbLinear
            | Self::ExtendedSrgb
            | Self::ExtendedDisplayP3
            | Self::Bt2100Pq
            | Self::Bt2100Hlg => true,
            Self::Srgb | Self::DisplayP3 => false,
        }
    }
}

/// Resolves whether a native Metal `Surface::configure` with compact wide-color requested uses a
/// 4-byte `BGR10_XR*` drawable format and what CoreGraphics color space must tag its layer.
///
/// Active only for opaque (`Opaque` or `Auto`, which resolves to `Opaque` on Metal) `Rgba16Float`
/// surfaces on `Apple3+` GPUs configured with `ExtendedSrgbLinear` (`BGR10_XR_sRGB`) or
/// `ExtendedSrgb` (`BGR10_XR`). Both store extended-sRGB gamma-encoded values in memory, so the
/// layer's color space is always `kCGColorSpaceExtendedSRGB`. Transparent windows, non-Apple3
/// GPUs, SDR formats, and PQ/HLG spaces return `None` and keep `RGBA16Float`.
pub(crate) const fn resolve_compact_wide_color(
    compact: bool,
    supports_bgr10_xr: bool,
    format: crate::types::TextureFormat,
    alpha_mode: crate::types::CompositeAlphaMode,
    color_space: crate::types::SurfaceColorSpace,
) -> Option<(crate::CompactWideColorFormat, CgColorSpaceKey)> {
    if !compact
        || !supports_bgr10_xr
        || !matches!(format, crate::types::TextureFormat::Rgba16Float)
        || !matches!(alpha_mode, crate::types::CompositeAlphaMode::Opaque | crate::types::CompositeAlphaMode::Auto)
    {
        return None;
    }
    match color_space {
        crate::types::SurfaceColorSpace::ExtendedSrgbLinear => Some((
            crate::CompactWideColorFormat::Bgr10XrSrgb,
            CgColorSpaceKey::ExtendedSrgb,
        )),
        crate::types::SurfaceColorSpace::ExtendedSrgb => Some((
            crate::CompactWideColorFormat::Bgr10Xr,
            CgColorSpaceKey::ExtendedSrgb,
        )),
        _ => None,
    }
}

/// Action `MetalSurface::configure` takes on `CAMetalLayer.colorspace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorSpaceAction {
    /// `SurfaceColorSpace::Auto`: preserve the layer's default/window-provided colorspace
    /// (including unmanaged `nil`), restoring it if a prior configure explicitly overrode it.
    PreserveAuto,
    /// Tag the layer with the resolved CoreGraphics color space constant.
    Tag(CgColorSpaceKey),
}

impl ColorSpaceAction {
    /// Whether the layer must opt into Extended Dynamic Range content.
    pub(crate) const fn wants_edr(self) -> bool {
        match self {
            Self::PreserveAuto => false,
            Self::Tag(key) => key.wants_edr(),
        }
    }
}

/// Opt-in HDR tone-mapping metadata attached to a `CAMetalLayer` via Core Animation's
/// `CAEDRMetadata` (see `rune_gpu::metal::set_edr_metadata`).
///
/// Leave unset (the default) when your application tone-maps HDR frames itself against
/// `Surface::display_hdr_info`. Set on PQ (`Bt2100Pq`) or HLG (`Bt2100Hlg`) surfaces to opt into
/// system optical-output-scale tone mapping.
#[derive(Clone, Debug, PartialEq)]
pub enum EdrMetadata {
    /// HDR10 static mastering display luminance bounds
    /// (`CAEDRMetadata.HDR10MetadataWithMinLuminance:maxLuminance:opticalOutputScale:`).
    Hdr10 {
        /// Minimum mastering display luminance in nits (for example `0.005`). Must be finite and `>= 0.0`.
        min_nits: f32,
        /// Maximum mastering display luminance in nits (for example `1000.0`). Must be finite and `> min_nits`.
        max_nits: f32,
        /// Reference SDR white level / optical output scale in nits (for example `100.0`). Must be finite and `> 0.0`.
        optical_output_scale: f32,
    },
    /// HDR10 raw SEI payloads (`CAEDRMetadata.HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:`).
    Hdr10Raw {
        /// Optional 24-byte big-endian SMPTE ST 2086 mastering display color volume payload.
        display_info: Option<Vec<u8>>,
        /// Optional 4-byte big-endian CTA-861.3 content light level info payload.
        content_info: Option<Vec<u8>>,
        /// Reference SDR white level / optical output scale in nits (for example `100.0`). Must be finite and `> 0.0`.
        optical_output_scale: f32,
    },
    /// Hybrid Log-Gamma system tone mapping (`CAEDRMetadata.HLGMetadata`).
    Hlg,
    /// Hybrid Log-Gamma with an 8-byte ISO/IEC 23008-2 ambient viewing environment SEI payload
    /// (`CAEDRMetadata.HLGMetadataWithAmbientViewingEnvironment:`, macOS 14.0+ / iOS 17.0+).
    HlgWithAmbientViewingEnvironment(Vec<u8>),
}

impl EdrMetadata {
    /// Validates luminance bounds, optical output scale, and SEI payload lengths before crossing
    /// into Core Animation.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Hdr10 { min_nits, max_nits, optical_output_scale } => {
                if !min_nits.is_finite() || *min_nits < 0.0 {
                    return Err("HDR10 min_nits must be finite and >= 0.0");
                }
                if !max_nits.is_finite() || *max_nits <= *min_nits {
                    return Err("HDR10 max_nits must be finite and > min_nits");
                }
                if !optical_output_scale.is_finite() || *optical_output_scale <= 0.0 {
                    return Err("HDR10 optical_output_scale must be finite and > 0.0");
                }
                Ok(())
            }
            Self::Hdr10Raw { display_info, content_info, optical_output_scale } => {
                if display_info.as_ref().is_some_and(|b| b.len() != HDR10_DISPLAY_INFO_LEN) {
                    return Err("HDR10 display_info must be exactly 24 bytes (SMPTE ST 2086)");
                }
                if content_info.as_ref().is_some_and(|b| b.len() != HDR10_CONTENT_INFO_LEN) {
                    return Err("HDR10 content_info must be exactly 4 bytes (CTA-861.3)");
                }
                if !optical_output_scale.is_finite() || *optical_output_scale <= 0.0 {
                    return Err("HDR10 optical_output_scale must be finite and > 0.0");
                }
                Ok(())
            }
            Self::Hlg => Ok(()),
            Self::HlgWithAmbientViewingEnvironment(bytes) => {
                if bytes.len() != HLG_AMBIENT_VIEWING_ENV_LEN {
                    return Err("HLG ambient viewing environment payload must be exactly 8 bytes");
                }
                Ok(())
            }
        }
    }

    /// Returns `true` when `self` satisfies [`Self::validate`].
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }
}

/// Returns the `SurfaceColorSpaces` supported for `format` on Metal, matching `wgpu-hal`'s Metal
/// adapter capabilities (`vendor/wgpu-hal/src/metal/adapter.rs`).
pub(crate) fn format_color_spaces(
    format: crate::types::TextureFormat,
    support: ColorSpaceSupport,
) -> crate::types::SurfaceColorSpaces {
    use crate::types::{SurfaceColorSpaces as CS, TextureFormat as F};
    if !SURFACE_FORMATS.contains(&format) {
        return CS::empty();
    }
    let mut color_spaces = CS::SRGB | CS::DISPLAY_P3;
    if format == F::Rgba16Float {
        // `Rgba16Float` enables Metal's extended dynamic range in linear (scRGB) and encoded
        // forms for BT.709 and Display-P3 gamuts.
        color_spaces |= CS::EXTENDED_SRGB_LINEAR | CS::EXTENDED_SRGB;
        if support.extended_display_p3 {
            color_spaces |= CS::EXTENDED_DISPLAY_P3;
        }
    }
    // PQ/HLG only on >= 10-bit formats: 8-bit PQ causes severe banding.
    if support.bt2100 && matches!(format, F::Rgba16Float | F::Rgb10a2Unorm) {
        color_spaces |= CS::BT2100_PQ | CS::BT2100_HLG;
    }
    color_spaces
}

/// Validates `(format, color_space)` for `MetalSurface::configure` and returns the CoreGraphics
/// action to apply, or a validation error containing `"surface color space"`.
pub(crate) fn validate_color_space(
    format: crate::types::TextureFormat,
    color_space: crate::types::SurfaceColorSpace,
    support: ColorSpaceSupport,
) -> Result<ColorSpaceAction, String> {
    use crate::types::{SurfaceColorSpace as CS, TextureFormat as F};
    match color_space {
        CS::Auto => Ok(ColorSpaceAction::PreserveAuto),
        CS::Srgb => Ok(ColorSpaceAction::Tag(CgColorSpaceKey::Srgb)),
        CS::DisplayP3 => {
            if SURFACE_FORMATS.contains(&format) {
                Ok(ColorSpaceAction::Tag(CgColorSpaceKey::DisplayP3))
            } else {
                Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} is not supported for format {format:?}"
                )))
            }
        }
        CS::ExtendedSrgbLinear => {
            if format == F::Rgba16Float {
                Ok(ColorSpaceAction::Tag(CgColorSpaceKey::ExtendedSrgbLinear))
            } else {
                Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} requires Rgba16Float (got {format:?})"
                )))
            }
        }
        CS::ExtendedSrgb => {
            if format == F::Rgba16Float {
                Ok(ColorSpaceAction::Tag(CgColorSpaceKey::ExtendedSrgb))
            } else {
                Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} requires Rgba16Float (got {format:?})"
                )))
            }
        }
        CS::ExtendedDisplayP3 => {
            if format != F::Rgba16Float {
                return Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} requires Rgba16Float (got {format:?})"
                )));
            }
            if !support.extended_display_p3 {
                return Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} is unavailable in CoreGraphics on this OS"
                )));
            }
            Ok(ColorSpaceAction::Tag(CgColorSpaceKey::ExtendedDisplayP3))
        }
        CS::Bt2100Pq | CS::Bt2100Hlg => {
            if !matches!(format, F::Rgba16Float | F::Rgb10a2Unorm) {
                return Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} requires Rgba16Float or Rgb10a2Unorm (got {format:?})"
                )));
            }
            if !support.bt2100 {
                return Err(invalid(format_args!(
                    "RUNE_GPU_BACKEND=metal: surface color space {color_space:?} requires macOS 11.0+ or iOS 14.0+"
                )));
            }
            let key = if color_space == CS::Bt2100Pq {
                CgColorSpaceKey::Bt2100Pq
            } else {
                CgColorSpaceKey::Bt2100Hlg
            };
            Ok(ColorSpaceAction::Tag(key))
        }
    }
}

/// Converts a `CGFloat` (`f64`) EDR reading to `f32`, rejecting non-finite values and `f32`
/// overflow so advisory headroom multipliers are always finite.
pub(crate) fn finite_f32(value: f64) -> Option<f32> {
    let narrowed = value as f32;
    (value.is_finite() && narrowed.is_finite()).then_some(narrowed)
}

/// Builds a [`crate::types::DisplayHdrInfo`] from Apple `NSScreen` / `UIScreen` relative EDR headroom
/// multipliers (`1.0` == SDR white), matching `vendor/wgpu-hal/src/metal/surface.rs`.
///
/// - `high_dynamic_range` tracks live `current > 1.0` (HDR active, not merely capable), or `None`
///   when `current` is non-finite.
/// - `reference <= 0.0` (AppKit returns `0.0` when no reference display preset is active) and
///   non-finite reads map to `None`.
/// - Apple exposes no absolute nits, CIE-xy primaries, gamut bucket (reliably), or panel bit
///   depth, so those fields remain `None`.
pub(crate) fn display_hdr_info_from_headroom(
    current: f64,
    potential: Option<f64>,
    reference: Option<f64>,
) -> crate::types::DisplayHdrInfo {
    let high_dynamic_range = current.is_finite().then_some(current > 1.0);
    let headroom = crate::types::DisplayHeadroom {
        current: finite_f32(current),
        potential: potential.and_then(finite_f32),
        reference: reference.and_then(finite_f32).filter(|&v| v > 0.0),
    };
    let coarse = crate::types::DisplayCoarseRange {
        high_dynamic_range,
        gamut: None,
    };
    crate::types::DisplayHdrInfo {
        luminance: None,
        headroom: Some(headroom),
        chromaticity: None,
        coarse: Some(coarse),
        bits_per_color: None,
    }
}

#[cfg(test)]
#[path = "surface_hdr_tests.rs"]
mod tests;

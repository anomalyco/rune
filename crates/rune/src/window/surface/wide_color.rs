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

/// Applies `depth` to a native Metal surface ahead of `Surface::configure`. No-op returning
/// `false` on non-Metal backends and `GpuBackend::Wgpu`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn apply_wide_color_depth(surface: &rune_gpu::Surface<'_>, depth: WideColorDepth) -> bool {
    crate::gpu::set_surface_compact_wide_color(surface, depth == WideColorDepth::Compact)
}

/// Whether `config` is an active wide-color extended-range sRGB surface
/// (`Rgba16Float` with `ExtendedSrgbLinear` or `ExtendedSrgb`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn is_wide_color_config(config: &rune_gpu::SurfaceConfiguration) -> bool {
    matches!(config.format, rune_gpu::TextureFormat::Rgba16Float)
        && matches!(
            config.color_space,
            rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear | rune_gpu::SurfaceColorSpace::ExtendedSrgb
        )
}

/// Active wide-color `SurfaceColorSpace` of `config`, or `None` for standard SDR surfaces.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const fn wide_color_space_of(
    config: &rune_gpu::SurfaceConfiguration,
) -> Option<rune_gpu::SurfaceColorSpace> {
    if is_wide_color_config(config) {
        Some(config.color_space)
    } else {
        None
    }
}

/// Effective `srgb_blend` mode matching a configured surface: wide-color `ExtendedSrgb` blends in
/// gamma space (`true`), `ExtendedSrgbLinear` blends in linear light (`false`), and standard SDR
/// surfaces follow `requested_srgb_blend`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn effective_srgb_blend_for_config(
    config: &rune_gpu::SurfaceConfiguration,
    requested_srgb_blend: bool,
) -> bool {
    if matches!(config.format, rune_gpu::TextureFormat::Rgba16Float) {
        match config.color_space {
            rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear => return false,
            rune_gpu::SurfaceColorSpace::ExtendedSrgb => return true,
            _ => {}
        }
    }
    requested_srgb_blend
}

#[cfg(not(target_arch = "wasm32"))]
fn supports_rgba16f_color_space(
    caps: &rune_gpu::SurfaceCapabilities,
    space: rune_gpu::SurfaceColorSpaces,
) -> bool {
    caps.formats.contains(&rune_gpu::TextureFormat::Rgba16Float)
        && caps.format_capabilities.iter().any(|fc| {
            fc.format == rune_gpu::TextureFormat::Rgba16Float && fc.color_spaces.contains(space)
        })
}

/// Whether `caps` advertises an opt-in wide-color extended-range linear sRGB surface
/// (`Rgba16Float` listed in `caps.formats` with `SurfaceColorSpaces::EXTENDED_SRGB_LINEAR`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn supports_wide_color(caps: &rune_gpu::SurfaceCapabilities) -> bool {
    supports_rgba16f_color_space(caps, rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
}

/// Whether `caps` advertises an opt-in wide-color extended-range gamma-encoded sRGB surface
/// (`Rgba16Float` listed in `caps.formats` with `SurfaceColorSpaces::EXTENDED_SRGB`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn supports_wide_color_srgb(caps: &rune_gpu::SurfaceCapabilities) -> bool {
    supports_rgba16f_color_space(caps, rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB)
}

/// Resolves a live `Tx::set_srgb_blend(desired_srgb)` request on an already-configured wide-color
/// `Rgba16Float` surface, returning `(next_color_space, effective_srgb_blend)`.
///
/// Switches between `ExtendedSrgb` and `ExtendedSrgbLinear` when advertised; otherwise stays on
/// `current` and clamps `effective_srgb_blend` to match so callers never loop re-acquiring.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resolve_wide_color_reblend(
    caps: &rune_gpu::SurfaceCapabilities,
    current: rune_gpu::SurfaceColorSpace,
    desired_srgb: bool,
) -> (rune_gpu::SurfaceColorSpace, bool) {
    if desired_srgb {
        if supports_wide_color_srgb(caps) {
            return (rune_gpu::SurfaceColorSpace::ExtendedSrgb, true);
        }
    } else if supports_wide_color(caps) {
        return (rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear, false);
    }
    (current, matches!(current, rune_gpu::SurfaceColorSpace::ExtendedSrgb))
}

/// Selects the surface `(format, view_formats, color_space)` from `caps` for `srgb_blend` and
/// optional `wide_color` using default linear wide-color blending ([`WideColorBlend::Linear`]).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn select_surface_format(
    caps: &rune_gpu::SurfaceCapabilities,
    srgb_blend: bool,
    wide_color: bool,
) -> Option<(rune_gpu::TextureFormat, Vec<rune_gpu::TextureFormat>, rune_gpu::SurfaceColorSpace)> {
    select_surface_format_with(caps, srgb_blend, wide_color, WideColorBlend::Linear)
}

/// Selects the surface `(format, view_formats, color_space)` from `caps` for `srgb_blend`,
/// optional `wide_color`, and `wide_color_blend`.
///
/// When `wide_color` is true:
/// - With `WideColorBlend::Srgb` and `srgb_blend == true`, selects `Rgba16Float` +
///   `SurfaceColorSpace::ExtendedSrgb` when advertised, falling back to `ExtendedSrgbLinear`
///   (linear wide-color) when only linear extended sRGB is supported (e.g. DX12 scRGB).
/// - Otherwise selects `Rgba16Float` + `SurfaceColorSpace::ExtendedSrgbLinear` when advertised.
/// - When the required extended sRGB color space is unsupported, falls back to standard 8-bit
///   sRGB / non-sRGB (`SurfaceColorSpace::Auto`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn select_surface_format_with(
    caps: &rune_gpu::SurfaceCapabilities,
    srgb_blend: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
) -> Option<(rune_gpu::TextureFormat, Vec<rune_gpu::TextureFormat>, rune_gpu::SurfaceColorSpace)> {
    let first = *caps.formats.first()?;
    if wide_color {
        if wide_color_blend == WideColorBlend::Srgb && srgb_blend && supports_wide_color_srgb(caps) {
            return Some((
                rune_gpu::TextureFormat::Rgba16Float,
                Vec::new(),
                rune_gpu::SurfaceColorSpace::ExtendedSrgb,
            ));
        }
        if supports_wide_color(caps) {
            return Some((
                rune_gpu::TextureFormat::Rgba16Float,
                Vec::new(),
                rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear,
            ));
        }
    }
    let srgb = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(first);
    if srgb_blend {
        let non_srgb = srgb.remove_srgb_suffix();
        if caps.formats.contains(&non_srgb) {
            Some((non_srgb, Vec::new(), rune_gpu::SurfaceColorSpace::Auto))
        } else {
            Some((srgb, vec![non_srgb], rune_gpu::SurfaceColorSpace::Auto))
        }
    } else {
        Some((srgb, Vec::new(), rune_gpu::SurfaceColorSpace::Auto))
    }
}

/// Reconfigures a live wide-color surface after a `Tx::set_srgb_blend` or
/// `Tx::set_wide_color_depth` change, rolling back on configure failure.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn reblend_wide_color(
    surface: &rune_gpu::Surface,
    gpu: &crate::render::Gpu,
    config: &mut rune_gpu::SurfaceConfiguration,
    renderer: &mut crate::render::Renderer,
    rt: &mut crate::runtime::RuntimeCore,
    wide_color_depth: &mut WideColorDepth,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
) -> bool {
    let caps = surface.get_capabilities(&gpu.adapter);
    let (next_space, effective) =
        resolve_wide_color_reblend(&caps, config.color_space, rt.srgb_blend());
    let desired_depth = rt.wide_color_depth();
    let prev_depth = *wide_color_depth;
    let depth_changed = desired_depth != prev_depth;
    if next_space != config.color_space || depth_changed {
        let prev_space = config.color_space;
        config.color_space = next_space;
        apply_wide_color_depth(surface, desired_depth);
        if let Err(error) = super::configure(surface, gpu, config) {
            config.color_space = prev_space;
            apply_wide_color_depth(surface, prev_depth);
            let msg = format!("could not reconfigure a wide-color surface: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                rt.window_key(),
                &msg,
            );
            return false;
        }
        #[cfg(target_os = "macos")]
        crate::platform::macos::apply_wide_color_layer(surface, config.color_space);
        *wide_color_depth = desired_depth;
        if depth_changed {
            renderer.release_damage_copy();
        }
        if let Some(meter) = meter {
            meter.configured();
        }
    }
    let prev_srgb = renderer.srgb_blend();
    rt.set_srgb_blend(effective);
    renderer.set_srgb_blend(effective);
    if prev_srgb != effective && !rt.text.atlas.resident_caches.is_empty() {
        rt.text.atlas.resident_caches.clear();
        rt.invalidate();
    }
    true
}
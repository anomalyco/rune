//! Output resolve modes and alpha conventions for [`LightRenderer`].
//!
//! By default [`LightRenderer`] performs an **opaque, SDR-referred resolve**
//! ([`OutputResolve::SDR_OPAQUE`]) on every target format — including `Rgba16Float` and
//! `Rgba32Float`: exposed radiance `col * exposure` passes through a fixed soft shoulder
//! (`knee = 0.8`, asymptote `1.0`) and output alpha is forced to `1.0`. Floating-point targets
//! skip only the manual sRGB transfer encode and interleaved-gradient dither so they store linear
//! light.
//!
//! Call [`LightRenderer::set_output_resolve`] to opt into display-referred EDR headroom
//! ([`ResolveMode::Headroom`]), unclamped scene-linear output ([`ResolveMode::Linear`]), or
//! premultiplied coverage preservation ([`OutputAlpha::Premultiplied`]) for downstream compositing.

#![forbid(unsafe_code)]

use crate::LightRenderer;

/// Knee of the soft shoulder as a fraction of the target headroom (`0.8` at SDR headroom `1.0`).
#[cfg(test)]
pub(crate) const SHOULDER_KNEE: f32 = 0.8;

/// `Frame.counts.w` flag bit: manually encode linear RGB to sRGB plus `±1` LSB IGN dither.
pub(crate) const FRAME_FLAG_ENCODE_SRGB: u32 = 1 << 2;
/// `Frame.counts.w` flag bit: skip the soft shoulder and write unclamped `col * exposure`.
pub(crate) const FRAME_FLAG_RESOLVE_LINEAR: u32 = 1 << 5;
/// `Frame.counts.w` flag bit: preserve premultiplied coverage instead of forcing `alpha = 1.0`.
pub(crate) const FRAME_FLAG_ALPHA_PREMUL: u32 = 1 << 6;

/// How [`LightRenderer`] maps exposed linear scene radiance (`col * exposure`) into the output
/// texture's dynamic range.
///
/// The default is [`Self::Sdr`]: an SDR-referred soft shoulder (`knee = 0.8`, asymptote `1.0`) even
/// on floating-point targets (`Rgba16Float`, `Rgba32Float`). Float targets still skip manual sRGB
/// encoding and dither so they hold linear light, while non-sRGB normalized targets receive sRGB
/// encoding plus `±1` LSB interleaved-gradient dither.
///
/// On non-floating-point targets, extended-range modes ([`Self::Headroom`] and [`Self::Linear`])
/// resolve effectively as [`Self::Sdr`] because normalized targets cannot store values above `1.0`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ResolveMode {
    /// SDR-referred soft shoulder: linear up to `0.8`, then
    /// `0.8 + 0.2 * (1.0 - exp(-(x - 0.8) / 0.2))` approaching `1.0`.
    ///
    /// Preserves the historical `rune-light` appearance on all target formats, including
    /// `Rgba16Float` and `Rgba32Float`.
    #[default]
    Sdr,
    /// Display-referred EDR soft shoulder scaled to linear `headroom` (`> 1.0`, relative to SDR
    /// reference white `1.0`, matching `rune::EdrHeadroom::current`).
    ///
    /// Identity (`1:1`) up to `0.8 * headroom`, then C¹-continuous exponential compression
    /// approaching `headroom`. Non-finite values and values `<= 1.0` sanitize to [`Self::Sdr`].
    /// Requires `Rgba16Float` or `Rgba32Float`; falls back to [`Self::Sdr`] on normalized targets.
    Headroom(f32),
    /// Unclamped scene-linear radiance (`col * exposure`) with no soft shoulder.
    ///
    /// Intended for floating-point intermediate targets (`Rgba16Float`, `Rgba32Float`) feeding a
    /// downstream HDR bloom, compositing, or display tone-mapping pass. Falls back to [`Self::Sdr`]
    /// on normalized targets.
    Linear,
}

impl ResolveMode {
    /// Normalize non-finite or `<= 1.0` [`Self::Headroom`] values to [`Self::Sdr`].
    #[inline]
    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Headroom(h) if h.is_finite() && h > 1.0 => Self::Headroom(h),
            Self::Headroom(_) | Self::Sdr => Self::Sdr,
            Self::Linear => Self::Linear,
        }
    }

    /// The mode actually applied when rendering to `format`.
    ///
    /// Normalized (non-float) targets cannot carry extended-linear values above `1.0`, so
    /// [`Self::Headroom`] and [`Self::Linear`] fall back to [`Self::Sdr`].
    #[inline]
    #[must_use]
    pub fn effective_for(self, format: rune_gpu::TextureFormat) -> Self {
        let mode = self.sanitized();
        if is_float_format(format) { mode } else { Self::Sdr }
    }
}

/// Alpha channel convention written by [`LightRenderer`]'s composite pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputAlpha {
    /// Force `alpha = 1.0` and shade every pixel as an opaque lit frame (default).
    ///
    /// `base.a` is ignored: `albedo_floor` and surface specular apply across the entire target,
    /// matching historical `rune-light` output.
    #[default]
    Opaque,
    /// Preserve premultiplied coverage for downstream `source-over` compositing
    /// (`ONE`, `ONE_MINUS_SRC_ALPHA`).
    ///
    /// - Surface coverage is `base_a = clamp(base.a, 0.0, 1.0)`; glyph coverage is
    ///   `text_a = clamp(text.a, 0.0, 1.0)`.
    /// - `base.rgb` and `text.rgb` are premultiplied linear; `albedo_floor` and surface specular
    ///   are scaled by `base_a` so transparent background pixels stay `(0, 0, 0, 0)` when no
    ///   atmospheric light is present.
    /// - Output alpha is always linear Porter-Duff coverage: `base_a + text_a * (1.0 - base_a)`.
    /// - Atmospheric light (god-ray shafts, visible lamp bulbs, GI air scatter) adds into
    ///   premultiplied RGB without raising alpha so glow composites additively over backdrops.
    /// - Any tone-mapping shoulder (`Sdr` or `Headroom`) runs directly on premultiplied exposed
    ///   RGB so additive air over `alpha == 0` stays finite and smoothly compressed.
    /// - Manual sRGB dither on non-sRGB normalized targets is skipped on empty `(0, 0, 0, 0)`
    ///   pixels.
    Premultiplied,
}

/// Explicit output-resolve contract for [`LightRenderer`]: dynamic-range tone mapping plus alpha
/// convention.
///
/// [`Default::default`] is [`Self::SDR_OPAQUE`] (`ResolveMode::Sdr` + `OutputAlpha::Opaque`), which
/// keeps the historical opaque, SDR-referred resolve even on `Rgba16Float` and `Rgba32Float`.
///
/// ```
/// use rune_light::{OutputAlpha, OutputResolve, ResolveMode};
///
/// assert_eq!(OutputResolve::default(), OutputResolve::SDR_OPAQUE);
/// let hdr = OutputResolve::headroom(3.5).with_alpha(OutputAlpha::Premultiplied);
/// assert_eq!(hdr.mode, ResolveMode::Headroom(3.5));
/// assert_eq!(hdr.alpha, OutputAlpha::Premultiplied);
/// assert_eq!(
///     hdr.effective_for(rune_gpu::TextureFormat::Rgba8Unorm),
///     OutputResolve { mode: ResolveMode::Sdr, alpha: OutputAlpha::Premultiplied },
/// );
/// assert_eq!(hdr.effective_for(rune_gpu::TextureFormat::Rgba16Float), hdr);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputResolve {
    /// Dynamic-range mapping applied to exposed linear radiance (`col * exposure`).
    pub mode: ResolveMode,
    /// Alpha channel convention written to the output texture.
    pub alpha: OutputAlpha,
}

impl OutputResolve {
    /// Default opaque, SDR-referred resolve (`knee = 0.8` -> `1.0`, `alpha = 1.0`).
    pub const SDR_OPAQUE: Self = Self { mode: ResolveMode::Sdr, alpha: OutputAlpha::Opaque };
    /// Unclamped scene-linear RGB with opaque `alpha = 1.0` (on floating-point targets).
    pub const LINEAR_OPAQUE: Self = Self { mode: ResolveMode::Linear, alpha: OutputAlpha::Opaque };
    /// Unclamped scene-linear RGB with premultiplied `source-over` coverage (on floating-point
    /// targets).
    pub const LINEAR_PREMULTIPLIED: Self = Self { mode: ResolveMode::Linear, alpha: OutputAlpha::Premultiplied };

    /// Opaque SDR-referred resolve (alias for [`Self::SDR_OPAQUE`]).
    #[inline]
    #[must_use]
    pub const fn sdr() -> Self {
        Self::SDR_OPAQUE
    }

    /// Opaque unclamped scene-linear resolve (alias for [`Self::LINEAR_OPAQUE`]).
    #[inline]
    #[must_use]
    pub const fn linear() -> Self {
        Self::LINEAR_OPAQUE
    }

    /// Opaque display-referred EDR shoulder scaled to `headroom` (sanitized; `<= 1.0` or non-finite
    /// becomes [`ResolveMode::Sdr`]).
    #[inline]
    #[must_use]
    pub fn headroom(headroom: f32) -> Self {
        Self { mode: ResolveMode::Headroom(headroom).sanitized(), alpha: OutputAlpha::Opaque }
    }

    /// Return a copy using `alpha` as the output alpha convention.
    #[inline]
    #[must_use]
    pub const fn with_alpha(mut self, alpha: OutputAlpha) -> Self {
        self.alpha = alpha;
        self
    }

    /// Return a copy with [`ResolveMode::sanitized`] applied.
    #[inline]
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self { mode: self.mode.sanitized(), alpha: self.alpha }
    }

    /// The resolve contract actually applied for `format`.
    ///
    /// [`Self::alpha`] is preserved across all target formats; [`Self::mode`] falls back to
    /// [`ResolveMode::Sdr`] on non-floating-point targets.
    #[inline]
    #[must_use]
    pub fn effective_for(self, format: rune_gpu::TextureFormat) -> Self {
        Self { mode: self.mode.effective_for(format), alpha: self.alpha }
    }
}

impl Default for OutputResolve {
    #[inline]
    fn default() -> Self {
        Self::SDR_OPAQUE
    }
}

/// Whether `format` is a floating-point RGBA target able to store linear extended-range values.
#[inline]
pub(crate) fn is_float_format(format: rune_gpu::TextureFormat) -> bool {
    matches!(format, rune_gpu::TextureFormat::Rgba16Float | rune_gpu::TextureFormat::Rgba32Float)
}

/// Packed uniform fields consumed by `shaders/composite.wgsl`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PackedResolve {
    pub(crate) flags: u32,
    pub(crate) headroom: f32,
}

/// Encode `output_format` and `resolve` into `Frame.counts.w` flag bits and `Frame.ext.z` headroom.
#[inline]
pub(crate) fn pack_frame_resolve(format: rune_gpu::TextureFormat, resolve: OutputResolve) -> PackedResolve {
    let float_target = is_float_format(format);
    let encode_srgb = !format.is_srgb() && !float_target;
    let effective = resolve.effective_for(format);
    let (linear_flag, headroom) = match effective.mode {
        ResolveMode::Sdr => (0, 1.0),
        ResolveMode::Headroom(h) => (0, h),
        ResolveMode::Linear => (FRAME_FLAG_RESOLVE_LINEAR, 1.0),
    };
    let premul_flag = match effective.alpha {
        OutputAlpha::Opaque => 0,
        OutputAlpha::Premultiplied => FRAME_FLAG_ALPHA_PREMUL,
    };
    let flags = if encode_srgb { FRAME_FLAG_ENCODE_SRGB } else { 0 } | linear_flag | premul_flag;
    PackedResolve { flags, headroom }
}

impl LightRenderer {
    /// Set how the composite pass maps exposed linear radiance and output alpha from the next
    /// [`LightRenderer::render`] call onward.
    ///
    /// Defaults to [`OutputResolve::SDR_OPAQUE`] (opaque, SDR-referred `0.8 -> 1.0` soft shoulder,
    /// `alpha = 1.0`) even on `Rgba16Float` / `Rgba32Float` targets. Non-finite or `<= 1.0`
    /// [`ResolveMode::Headroom`] values are sanitized to [`ResolveMode::Sdr`]. Extended-range modes
    /// take effect on floating-point targets and fall back to [`ResolveMode::Sdr`] on normalized
    /// targets; inspect the active contract with [`LightRenderer::effective_output_resolve`].
    pub fn set_output_resolve(&mut self, resolve: OutputResolve) {
        self.output_resolve = resolve.sanitized();
    }

    /// The requested (sanitized) output resolve contract.
    pub fn output_resolve(&self) -> OutputResolve {
        self.output_resolve
    }

    /// The output resolve contract actually applied for [`Self::output_format`].
    pub fn effective_output_resolve(&self) -> OutputResolve {
        self.output_resolve.effective_for(self.output_format)
    }
}

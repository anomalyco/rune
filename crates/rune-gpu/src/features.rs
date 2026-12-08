//! Per-device optional `wgpu::Features` and texture format capability gating for Rune's native
//! Metal backend.
//!
//! `METAL_FEATURES` is the union of features the native backend implements; [`metal_features`]
//! narrows it to what a specific `MTLDevice` actually supports based on Metal GPU family,
//! `-[MTLDevice supports32BitFloatFiltering]`, stage-boundary timestamp counter sampling, and
//! selected MSL version so older Intel/OCLP Macs, pre-A9 Apple GPUs, and iOS chips without 32-bit
//! float filtering never falsely advertise unsupported capabilities.

/// Minimum MSL `(major, minor)` version required to offer `SHADER_F16` (`half` types and
/// arithmetic). MSL defines `half` starting in 1.1 on macOS (1.0 on iOS); Rune's runtime MSL
/// fallback floor is `2.3` (`crate::msl_version::MSL_VERSIONS`).
pub(crate) const SHADER_F16_MIN_MSL: (u8, u8) = (2, 3);

/// The wgpu features Rune's native Metal backend can offer when the underlying `MTLDevice`
/// supports them: a compositor requesting others draws with wgpu unless the app or
/// `RUNE_GPU_BACKEND` asked for this backend (`crate::backend::wgpu_for`).
pub(crate) const METAL_FEATURES: wgpu::Features = wgpu::Features::TIMESTAMP_QUERY
    .union(wgpu::Features::IMMEDIATES)
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::DEPTH_CLIP_CONTROL)
    .union(wgpu::Features::PIPELINE_CACHE)
    .union(wgpu::Features::FLOAT32_FILTERABLE)
    .union(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    .union(wgpu::Features::SHADER_F16);

/// Hardware and compiler capabilities probed from an `MTLDevice`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetalCapabilities {
    /// Device supports stage-boundary counter sampling and exposes a `"timestamp"` counter set.
    pub(crate) timestamp_query: bool,
    /// `supportsFamily(MTLGPUFamily::Apple1)` (Apple A7+ and all Apple Silicon GPUs).
    pub(crate) apple1: bool,
    /// `supportsFamily(MTLGPUFamily::Apple3)` (Apple A9+, Apple Silicon, etc.).
    pub(crate) apple3: bool,
    /// `supportsFamily(MTLGPUFamily::Apple9)` (Apple A17 Pro, M3+, etc.).
    pub(crate) apple9: bool,
    /// `supportsFamily(MTLGPUFamily::Mac2)` (all macOS Mac 2 family GPUs: Intel, AMD, Apple Silicon).
    pub(crate) mac2: bool,
    /// `supportsFamily(MTLGPUFamily::Metal3)` (Apple Silicon M1+/A13+ and AMD Vega/RDNA).
    pub(crate) metal3: bool,
    /// Result of `-[MTLDevice supports32BitFloatFiltering]`, or `None` when the OS or proxy class
    /// (such as `CaptureMTLDevice`) does not declare the selector.
    pub(crate) float32_filtering: Option<bool>,
    /// Initial MSL `(major, minor)` language version selected for the device and OS.
    pub(crate) msl_version: (u8, u8),
}

/// Supported MSAA sample counts probed via `-[MTLDevice supportsTextureSampleCount:]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SampleCounts {
    pub(crate) x2: bool,
    pub(crate) x4: bool,
    pub(crate) x8: bool,
}

/// Whether `caps` supports linear/trilinear filtering on `R32Float`, `Rg32Float`, and
/// `Rgba32Float` textures (`FLOAT32_FILTERABLE`).
///
/// Uses the runtime `supports32BitFloatFiltering` query whenever available; when the selector is
/// absent (for example on a `CaptureMTLDevice` proxy or pre-macOS 11 / iOS 14), falls back to the
/// Metal Feature Set Table guarantee (`Mac2` or `Apple9`).
pub(crate) const fn supports_float32_filterable(caps: MetalCapabilities) -> bool {
    match caps.float32_filtering {
        Some(supported) => supported,
        None => caps.mac2 || caps.apple9,
    }
}

/// Whether `caps` supports full renderable, blendable, multisampled, and writable
/// `Rg11b10Ufloat` (`MTLPixelFormatRG11B10Float`) capabilities (`RG11B10UFLOAT_RENDERABLE`).
///
/// Matches Metal Feature Set Tables and `wgpu-hal`'s `RG11B10FLOAT_ALL` tier (`Apple3+` or `Mac2`
/// or `Metal3`).
pub(crate) const fn supports_rg11b10ufloat_renderable(caps: MetalCapabilities) -> bool {
    caps.apple3 || caps.mac2 || caps.metal3
}

/// Whether `caps` supports `enable f16;` (`half`) types and arithmetic in MSL shaders
/// (`SHADER_F16`).
///
/// Requires a recognized Metal GPU family (`Apple1+`, `Mac2`, or `Metal3`) and at least
/// [`SHADER_F16_MIN_MSL`] (`2.3`, matching Rune's runtime MSL fallback floor).
pub(crate) const fn supports_shader_f16(caps: MetalCapabilities) -> bool {
    (caps.apple1 || caps.mac2 || caps.metal3)
        && crate::msl_version::encode_msl_version(caps.msl_version)
            >= crate::msl_version::encode_msl_version(SHADER_F16_MIN_MSL)
}

/// Computes the exact `wgpu::Features` advertised for a Metal adapter with `caps`.
pub(crate) fn metal_features(caps: MetalCapabilities) -> wgpu::Features {
    let mut features = METAL_FEATURES;
    features.set(wgpu::Features::TIMESTAMP_QUERY, caps.timestamp_query);
    features.set(
        wgpu::Features::FLOAT32_FILTERABLE,
        supports_float32_filterable(caps),
    );
    features.set(
        wgpu::Features::RG11B10UFLOAT_RENDERABLE,
        supports_rg11b10ufloat_renderable(caps),
    );
    features.set(wgpu::Features::SHADER_F16, supports_shader_f16(caps));
    features
}

/// Computes `wgpu::TextureFormatFeatures` for `format` on a Metal adapter exposing
/// `adapter_features` and `samples`, keeping `R32Float`/`Rg32Float`/`Rgba32Float` filtering and
/// `Rg11b10Ufloat` render/blend/MSAA/storage capabilities aligned with `adapter_features`.
pub(crate) fn texture_format_features(
    format: wgpu::TextureFormat,
    adapter_features: wgpu::Features,
    samples: SampleCounts,
) -> wgpu::TextureFormatFeatures {
    use wgpu::{TextureFormat as Tf, TextureFormatFeatureFlags as F, TextureUsages as U};
    let mut allowed_usages = U::all();
    let float = format
        .sample_type(None, None)
        .is_some_and(|t| matches!(t, wgpu::TextureSampleType::Float { .. }));
    let mut flags = if float {
        F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE
    } else {
        F::empty()
    };
    if !format.is_compressed() {
        if samples.x2 {
            flags |= F::MULTISAMPLE_X2;
        }
        if samples.x4 {
            flags |= F::MULTISAMPLE_X4;
        }
        if samples.x8 {
            flags |= F::MULTISAMPLE_X8;
        }
    }
    match format {
        Tf::R32Float | Tf::Rg32Float | Tf::Rgba32Float
            if !adapter_features.contains(wgpu::Features::FLOAT32_FILTERABLE) =>
        {
            flags.remove(F::FILTERABLE);
        }
        Tf::Rg11b10Ufloat
            if !adapter_features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) =>
        {
            allowed_usages.remove(U::RENDER_ATTACHMENT | U::STORAGE_BINDING);
            flags.remove(
                F::BLENDABLE
                    | F::MULTISAMPLE_RESOLVE
                    | F::MULTISAMPLE_X2
                    | F::MULTISAMPLE_X4
                    | F::MULTISAMPLE_X8,
            );
        }
        _ => {}
    }
    wgpu::TextureFormatFeatures {
        allowed_usages,
        flags,
    }
}

#[cfg(test)]
#[path = "features_tests.rs"]
mod tests;

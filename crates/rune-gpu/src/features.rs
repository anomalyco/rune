//! Per-device optional `wgpu::Features`, texture format capability gating, and compressed texture
//! copy/validation helpers for Rune's native Metal backend.
//!
//! `METAL_FEATURES` is the union of features the native backend implements; [`metal_features`]
//! narrows it to what a specific `MTLDevice` actually supports based on Metal GPU family,
//! `-[MTLDevice supports32BitFloatFiltering]`, `-[MTLDevice supportsBCTextureCompression]`,
//! stage-boundary timestamp counter sampling, and selected MSL version so older Intel/OCLP Macs,
//! pre-A9 Apple GPUs, and iOS chips never falsely advertise unsupported capabilities.

/// Minimum MSL `(major, minor)` version required to offer `SHADER_F16` (`half` types and
/// arithmetic). MSL defines `half` starting in 1.1 on macOS (1.0 on iOS); Rune's runtime MSL
/// fallback floor is `2.3` (`crate::msl_version::MSL_VERSIONS`).
pub(crate) const SHADER_F16_MIN_MSL: (u8, u8) = (2, 3);

/// Exact texture usages allowed on compressed (BC, ETC2/EAC, ASTC) formats: sample and copy only,
/// never render/transient attachment or storage binding.
pub(crate) const COMPRESSED_TEXTURE_USAGES: wgpu::TextureUsages = wgpu::TextureUsages::COPY_SRC
    .union(wgpu::TextureUsages::COPY_DST)
    .union(wgpu::TextureUsages::TEXTURE_BINDING);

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
    .union(wgpu::Features::SHADER_F16)
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ETC2)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_HDR)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D);

/// Hardware and compiler capabilities probed from an `MTLDevice`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetalCapabilities {
    /// Device supports stage-boundary counter sampling and exposes a `"timestamp"` counter set.
    pub(crate) timestamp_query: bool,
    /// `supportsFamily(MTLGPUFamily::Apple1)` (Apple A7+ and all Apple Silicon GPUs).
    pub(crate) apple1: bool,
    /// `supportsFamily(MTLGPUFamily::Apple2)` (Apple A8+ and all Apple Silicon GPUs: ETC2/EAC and
    /// ASTC LDR/sRGB pixel formats).
    pub(crate) apple2: bool,
    /// `supportsFamily(MTLGPUFamily::Apple3)` (Apple A9+, Apple Silicon, etc.: `Rg11b10Ufloat`
    /// renderability and compressed 3D ASTC sliced textures).
    pub(crate) apple3: bool,
    /// `supportsFamily(MTLGPUFamily::Apple6)` (Apple A13+, Apple Silicon M1+: ASTC HDR formats).
    pub(crate) apple6: bool,
    /// `supportsFamily(MTLGPUFamily::Apple9)` (Apple A17 Pro, M3+, etc.).
    pub(crate) apple9: bool,
    /// `supportsFamily(MTLGPUFamily::Mac2)` (all macOS Mac 2 family GPUs: Intel, AMD, Apple Silicon).
    pub(crate) mac2: bool,
    /// `supportsFamily(MTLGPUFamily::Metal3)` (Apple Silicon M1+/A13+ and AMD Vega/RDNA).
    pub(crate) metal3: bool,
    /// Result of `-[MTLDevice supports32BitFloatFiltering]`, or `None` when the OS or proxy class
    /// (such as `CaptureMTLDevice`) does not declare the selector.
    pub(crate) float32_filtering: Option<bool>,
    /// Result of `-[MTLDevice supportsBCTextureCompression]`, or `None` when the OS or proxy class
    /// (such as `CaptureMTLDevice`) does not declare the selector.
    pub(crate) bc_texture_compression: Option<bool>,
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

/// Whether `caps` supports BC1–BC7 compressed texture formats (`TEXTURE_COMPRESSION_BC` and
/// `TEXTURE_COMPRESSION_BC_SLICED_3D`).
///
/// Uses `-[MTLDevice supportsBCTextureCompression]` whenever available; when the selector is
/// absent (for example on a `CaptureMTLDevice` proxy or pre-iOS 16.4), falls back to `Mac2`.
pub(crate) const fn supports_texture_compression_bc(caps: MetalCapabilities) -> bool {
    match caps.bc_texture_compression {
        Some(supported) => supported,
        None => caps.mac2,
    }
}

/// Whether `caps` supports ETC2 and EAC compressed texture formats (`TEXTURE_COMPRESSION_ETC2`,
/// `Apple2+` per Apple Metal Feature Set Tables; never on Intel/AMD `Mac2`-only GPUs).
pub(crate) const fn supports_texture_compression_etc2(caps: MetalCapabilities) -> bool {
    caps.apple2
}

/// Whether `caps` supports ASTC LDR and sRGB compressed texture formats
/// (`TEXTURE_COMPRESSION_ASTC`, `Apple2+`).
pub(crate) const fn supports_texture_compression_astc(caps: MetalCapabilities) -> bool {
    caps.apple2
}

/// Whether `caps` supports ASTC HDR compressed texture formats (`TEXTURE_COMPRESSION_ASTC_HDR`,
/// `Apple6+`, i.e., A13+ and all Apple Silicon M-series GPUs).
pub(crate) const fn supports_texture_compression_astc_hdr(caps: MetalCapabilities) -> bool {
    caps.apple6
}

/// Whether `caps` supports sliced 3D ASTC compressed textures (`TEXTURE_COMPRESSION_ASTC_SLICED_3D`,
/// `Apple3+`).
pub(crate) const fn supports_texture_compression_astc_sliced_3d(caps: MetalCapabilities) -> bool {
    caps.apple3
}

/// Computes the exact `wgpu::Features` advertised for a Metal adapter with `caps`.
pub(crate) fn metal_features(caps: MetalCapabilities) -> wgpu::Features {
    let mut features = METAL_FEATURES;
    let bc = supports_texture_compression_bc(caps);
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
    features.set(wgpu::Features::TEXTURE_COMPRESSION_BC, bc);
    features.set(wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D, bc);
    features.set(
        wgpu::Features::TEXTURE_COMPRESSION_ETC2,
        supports_texture_compression_etc2(caps),
    );
    features.set(
        wgpu::Features::TEXTURE_COMPRESSION_ASTC,
        supports_texture_compression_astc(caps),
    );
    features.set(
        wgpu::Features::TEXTURE_COMPRESSION_ASTC_HDR,
        supports_texture_compression_astc_hdr(caps),
    );
    features.set(
        wgpu::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
        supports_texture_compression_astc_sliced_3d(caps),
    );
    features
}

/// Computes `wgpu::TextureFormatFeatures` for `format` on a Metal adapter exposing
/// `adapter_features` and `samples`.
///
/// Compressed formats (BC, ETC2/EAC, ASTC) are strictly sample/filter/copy-only when their
/// required feature is advertised (never `RENDER_ATTACHMENT`, `TRANSIENT_ATTACHMENT`,
/// `STORAGE_BINDING`, `BLENDABLE`, or `MULTISAMPLE_*`), and report empty usages and flags when
/// unsupported by the adapter.
pub(crate) fn texture_format_features(
    format: wgpu::TextureFormat,
    adapter_features: wgpu::Features,
    samples: SampleCounts,
) -> wgpu::TextureFormatFeatures {
    use wgpu::{TextureFormat as Tf, TextureFormatFeatureFlags as F, TextureUsages as U};
    if format.is_compressed() {
        let required = format.required_features();
        return if !required.is_empty() && adapter_features.contains(required) {
            wgpu::TextureFormatFeatures {
                allowed_usages: COMPRESSED_TEXTURE_USAGES,
                flags: F::FILTERABLE,
            }
        } else {
            wgpu::TextureFormatFeatures {
                allowed_usages: U::empty(),
                flags: F::empty(),
            }
        };
    }
    let mut allowed_usages = U::all();
    let float = format
        .sample_type(None, None)
        .is_some_and(|t| matches!(t, wgpu::TextureSampleType::Float { .. }));
    let mut flags = if float {
        F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE
    } else {
        F::empty()
    };
    if samples.x2 {
        flags |= F::MULTISAMPLE_X2;
    }
    if samples.x4 {
        flags |= F::MULTISAMPLE_X4;
    }
    if samples.x8 {
        flags |= F::MULTISAMPLE_X8;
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

/// Validates a compressed `TextureDescriptor` against `device_features` and WebGPU/Metal rules so
/// unsupported formats, disallowed usages (`RENDER_ATTACHMENT`, `STORAGE_BINDING`, etc.),
/// multisampling, invalid dimensions, misaligned block extents, and incompatible `view_formats`
/// fail cleanly as validation errors instead of panicking or hitting Metal API assertions.
pub(crate) fn validate_compressed_texture(
    desc: &wgpu::TextureDescriptor<'_>,
    device_features: wgpu::Features,
) -> Result<(), String> {
    if !desc.format.is_compressed() {
        return Ok(());
    }
    let name = desc.label.unwrap_or("texture");
    let required = desc.format.required_features();
    if required.is_empty() || !device_features.contains(required) {
        return Err(format!(
            "{name}: texture format {:?} requires {required:?}, which is not enabled on this Metal device",
            desc.format,
        ));
    }
    match desc.dimension {
        wgpu::TextureDimension::D2 => {}
        wgpu::TextureDimension::D3 => {
            let sliced = if desc.format.is_bcn() {
                Some(wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
            } else if desc.format.is_astc() {
                Some(wgpu::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D)
            } else {
                None
            };
            match sliced {
                Some(feat) if device_features.contains(feat) => {}
                Some(feat) => {
                    return Err(format!(
                        "{name}: 3D compressed texture format {:?} requires {feat:?}, which is not enabled on this Metal device",
                        desc.format,
                    ));
                }
                None => {
                    return Err(format!(
                        "{name}: compressed texture format {:?} cannot be created with dimension D3",
                        desc.format,
                    ));
                }
            }
        }
        wgpu::TextureDimension::D1 => {
            return Err(format!(
                "{name}: compressed texture format {:?} cannot be created with dimension D1",
                desc.format,
            ));
        }
    }
    if desc.usage.is_empty() {
        return Err(format!("{name}: texture usage must not be empty"));
    }
    let disallowed = desc.usage - COMPRESSED_TEXTURE_USAGES;
    if !disallowed.is_empty() {
        return Err(format!(
            "{name}: compressed texture format {:?} does not allow usages {disallowed:?} (only COPY_SRC | COPY_DST | TEXTURE_BINDING)",
            desc.format,
        ));
    }
    if desc.sample_count > 1 {
        return Err(format!(
            "{name}: compressed texture format {:?} cannot be multisampled (sample_count={})",
            desc.format, desc.sample_count,
        ));
    }
    if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers == 0 {
        return Err(format!(
            "{name}: compressed texture format {:?} has zero extent {}x{}x{}",
            desc.format, desc.size.width, desc.size.height, desc.size.depth_or_array_layers,
        ));
    }
    let (bw, bh) = desc.format.block_dimensions();
    if !desc.size.width.is_multiple_of(bw) || !desc.size.height.is_multiple_of(bh) {
        return Err(format!(
            "{name}: compressed texture format {:?} extent {}x{} must be a multiple of block size {bw}x{bh}",
            desc.format, desc.size.width, desc.size.height,
        ));
    }
    let max_mips = desc.size.max_mips(desc.dimension);
    if desc.mip_level_count == 0 || desc.mip_level_count > max_mips {
        return Err(format!(
            "{name}: compressed texture format {:?} mip_level_count {} out of range 1..={max_mips}",
            desc.format, desc.mip_level_count,
        ));
    }
    for &vf in desc.view_formats {
        if vf.remove_srgb_suffix() != desc.format.remove_srgb_suffix() {
            return Err(format!(
                "{name}: view format {vf:?} is incompatible with compressed texture format {:?}",
                desc.format,
            ));
        }
    }
    Ok(())
}

/// Clamps a block-aligned `(size.width, size.height)` to the remaining virtual extent of `mip`
/// from `origin`.
///
/// WebGPU specifies compressed texture copy extents in physical (block-rounded) texels, whereas
/// Metal's buffer↔texture blit encoders expect virtual mip extents (matching `wgpu-hal`'s
/// `max_copy_size().min()`). For texture→texture copies Metal takes physical sizes directly.
pub(crate) fn clamp_copy_size_to_mip_virtual(
    texture_size: wgpu::Extent3d,
    mip: u32,
    origin: wgpu::Origin3d,
    size: wgpu::Extent3d,
) -> (u32, u32) {
    let mip_w = texture_size.width.checked_shr(mip).unwrap_or(0).max(1);
    let mip_h = texture_size.height.checked_shr(mip).unwrap_or(0).max(1);
    let max_w = mip_w.saturating_sub(origin.x);
    let max_h = mip_h.saturating_sub(origin.y);
    (size.width.min(max_w), size.height.min(max_h))
}

/// Repacks compressed block rows into a tightly packed buffer when `row_stride` is not a multiple
/// of `format`'s block copy size, returning `(packed, row_bytes, image_bytes)`.
///
/// Returns `None` when `format` is uncompressed, when `row_stride` is already block-aligned, or
/// when only a single block row of a single slice is transferred (where no row stride is stepped).
pub(crate) fn pack_block_rows(
    data: &[u8],
    format: wgpu::TextureFormat,
    size: wgpu::Extent3d,
    row_stride: usize,
    image_stride: usize,
) -> Option<(Vec<u8>, usize, usize)> {
    if !format.is_compressed() {
        return None;
    }
    let block = usize::try_from(format.block_copy_size(None)?).ok()?;
    let (bw, bh) = format.block_dimensions();
    let width_blocks = usize::try_from(size.width.div_ceil(bw)).ok()?;
    let height_blocks = usize::try_from(size.height.div_ceil(bh)).ok()?;
    let slices = usize::try_from(size.depth_or_array_layers).ok()?;
    let row_bytes = width_blocks.checked_mul(block)?;
    if row_stride.is_multiple_of(block) || (height_blocks <= 1 && slices <= 1) {
        return None;
    }
    let image_bytes = row_bytes.checked_mul(height_blocks)?;
    let total = image_bytes.checked_mul(slices)?;
    let mut packed = Vec::with_capacity(total);
    for slice in 0..slices {
        let slice_base = slice.checked_mul(image_stride)?;
        for row in 0..height_blocks {
            let start = slice_base.checked_add(row.checked_mul(row_stride)?)?;
            let end = start.checked_add(row_bytes)?;
            packed.extend_from_slice(data.get(start..end)?);
        }
    }
    Some((packed, row_bytes, image_bytes))
}

#[cfg(test)]
#[path = "features_tests.rs"]
mod tests;

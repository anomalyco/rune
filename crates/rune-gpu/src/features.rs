//! Per-device optional `crate::types::Features`, texture format capability gating, and compressed texture
//! copy/validation helpers for Rune's native Metal backend.
//!
//! `METAL_FEATURES` is the union of features the native backend implements; [`metal_features`]
//! narrows it to what a specific `MTLDevice` actually supports based on Metal GPU family,
//! `-[MTLDevice supports32BitFloatFiltering]`, `-[MTLDevice supportsBCTextureCompression]`,
//! `-[MTLDevice newBinaryArchiveWithDescriptor:error:]` / `-[MTLDevice architecture]`,
//! stage-boundary timestamp counter sampling, and selected MSL version so older Intel/OCLP Macs,
//! paravirtualized macOS GPUs, pre-A9 Apple GPUs, and iOS chips never falsely advertise
//! unsupported capabilities.

/// Minimum MSL `(major, minor)` version required to offer `SHADER_F16` (`half` types and
/// arithmetic). MSL defines `half` starting in 1.1 on macOS (1.0 on iOS); Rune's runtime MSL
/// fallback floor is `2.3` (`crate::msl_version::MSL_VERSIONS`).
pub(crate) const SHADER_F16_MIN_MSL: (u8, u8) = (2, 3);

/// Minimum MSL `(major, minor)` version required to offer `SUBGROUP` (SIMD-group and quad-group
/// permute/reduction operations in compute and fragment shaders on macOS and iOS).
pub(crate) const SUBGROUP_MIN_MSL: (u8, u8) = (2, 3);

/// Sample-and-copy-only texture usages (no render/transient attachment or storage binding), used
/// for compressed (BC, ETC2/EAC, ASTC) formats, `Rgb9e5Ufloat`, and `Rg11b10Ufloat` without
/// `RG11B10UFLOAT_RENDERABLE`.
pub(crate) const SAMPLE_AND_COPY_USAGES: crate::types::TextureUsages = crate::types::TextureUsages::COPY_SRC
    .union(crate::types::TextureUsages::COPY_DST)
    .union(crate::types::TextureUsages::TEXTURE_BINDING);

/// Exact texture usages allowed on compressed (BC, ETC2/EAC, ASTC) formats: sample and copy only,
/// never render/transient attachment or storage binding.
pub(crate) const COMPRESSED_TEXTURE_USAGES: crate::types::TextureUsages = SAMPLE_AND_COPY_USAGES;

/// The wgpu features Rune's native Metal backend can offer when the underlying `MTLDevice`
/// supports them: a compositor requesting others draws with wgpu unless the app or
/// `RUNE_GPU_BACKEND` asked for this backend (`crate::backend::wgpu_for`).
///
/// `PIPELINE_STATISTICS_QUERY`, `MULTI_DRAW_INDIRECT_COUNT`, `UNIFORM_BUFFER_BINDING_ARRAYS`,
/// `ACCELERATION_STRUCTURE_BINDING_ARRAY`, `EXPERIMENTAL_RAY_HIT_VERTEX_RETURN`, and
/// `EXPERIMENTAL_RAY_TRACING_PIPELINES` are intentionally excluded (matching `wgpu-hal` 30.0.1
/// on Metal).
pub(crate) const METAL_FEATURES: crate::types::Features = crate::types::Features::TIMESTAMP_QUERY
    .union(crate::types::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
    .union(crate::types::Features::TIMESTAMP_QUERY_INSIDE_PASSES)
    .union(crate::types::Features::INDIRECT_FIRST_INSTANCE)
    .union(crate::types::Features::IMMEDIATES)
    .union(crate::types::Features::DEPTH32FLOAT_STENCIL8)
    .union(crate::types::Features::DEPTH_CLIP_CONTROL)
    .union(crate::types::Features::PIPELINE_CACHE)
    .union(crate::types::Features::CLEAR_TEXTURE)
    .union(crate::types::Features::EXTERNAL_TEXTURE)
    .union(crate::types::Features::FLOAT32_FILTERABLE)
    .union(crate::types::Features::RG11B10UFLOAT_RENDERABLE)
    .union(crate::types::Features::SHADER_F16)
    .union(crate::types::Features::SUBGROUP)
    .union(crate::types::Features::TEXTURE_COMPRESSION_BC)
    .union(crate::types::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
    .union(crate::types::Features::TEXTURE_COMPRESSION_ETC2)
    .union(crate::types::Features::TEXTURE_COMPRESSION_ASTC)
    .union(crate::types::Features::TEXTURE_COMPRESSION_ASTC_HDR)
    .union(crate::types::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D)
    .union(crate::types::Features::TEXTURE_BINDING_ARRAY)
    .union(crate::types::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING);

/// Hardware and compiler capabilities probed from an `MTLDevice`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetalCapabilities {
    /// Device supports stage-boundary counter sampling (`AtStageBoundary`) and exposes a
    /// `"timestamp"` counter set.
    pub(crate) timestamp_query: bool,
    /// Device supports blit-boundary counter sampling (`AtBlitBoundary`) via
    /// `-[MTLBlitCommandEncoder sampleCountersInBuffer:atSampleIndex:withBarrier:]`.
    #[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
    pub(crate) timestamp_at_blit_boundary: bool,
    /// Device supports draw-boundary counter sampling (`AtDrawBoundary`) via
    /// `-[MTLRenderCommandEncoder sampleCountersInBuffer:atSampleIndex:withBarrier:]`.
    pub(crate) timestamp_at_draw_boundary: bool,
    /// Device supports dispatch-boundary counter sampling (`AtDispatchBoundary`) via
    /// `-[MTLComputeCommandEncoder sampleCountersInBuffer:atSampleIndex:withBarrier:]`.
    pub(crate) timestamp_at_dispatch_boundary: bool,
    /// Device exposes Metal's `"statistic"` counter set (`MTLCommonCounterSetStatistic`).
    /// Probed honestly for diagnostics only; `PIPELINE_STATISTICS_QUERY` stays unadvertised.
    #[allow(dead_code, reason = "probed for honest diagnostics; PIPELINE_STATISTICS_QUERY stays unadvertised on Metal")]
    pub(crate) statistic_counter_set: bool,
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
    /// `supportsFamily(MTLGPUFamily::Apple7)` (Apple A14+, Apple Silicon M1+: SIMD-scoped reductions).
    pub(crate) apple7: bool,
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
    /// Whether the device can safely create an `MTLBinaryArchive` (`PIPELINE_CACHE`), probed from
    /// `MTLGPUFamily::Apple1`, non-paravirtual device name,
    /// `-[MTLDevice newBinaryArchiveWithDescriptor:error:]`, and a non-nil
    /// `-[MTLDevice architecture]` with a non-empty `name` (macOS 13+ / iOS 16+ / tvOS 16+ /
    /// visionOS 1+). Fails closed (`false`) when `Some(false)` or `None`.
    pub(crate) binary_archive: Option<bool>,
    /// `argumentBuffersSupport() >= MTLArgumentBuffersTier::Tier2` (Metal Tier 2 argument buffers).
    pub(crate) argument_buffers_tier2: bool,
    /// Both `-[MTLDevice supportsRaytracing]` and `-[MTLDevice supportsRaytracingFromRender]`.
    pub(crate) supports_raytracing: bool,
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

/// Whether `name` identifies a paravirtualized macOS Metal GPU (`Apple Paravirtual device`,
/// `Apple Paravirtual device GPU`, etc., case-insensitive).
pub(crate) fn is_paravirtual_metal_device_name(name: &str) -> bool {
    crate::shared_texture::is_paravirtual_device(name)
}

/// Whether `caps` can safely back `PIPELINE_CACHE` with an `MTLBinaryArchive`.
///
/// Fails closed: requires an Apple-family GPU (`MTLGPUFamily::Apple1`, excluding Intel/AMD
/// x86_64 Macs and Intel macOS VMs where `MTLLoader` can abort on a `nil` internal target
/// architecture) AND an explicit `Some(true)` runtime probe confirming a non-paravirtual device,
/// `newBinaryArchiveWithDescriptor:error:`, and a non-nil `-[MTLDevice architecture]` with a
/// non-empty `name` (macOS 13+ / iOS 16+ / tvOS 16+ / visionOS 1+).
pub(crate) const fn supports_pipeline_cache(caps: MetalCapabilities) -> bool {
    caps.apple1 && matches!(caps.binary_archive, Some(true))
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

/// Whether `caps` supports indirect draw/dispatch argument buffers and non-zero `first_instance`
/// (`baseInstance`) in indirect draws (`INDIRECT_FIRST_INSTANCE`).
///
/// Matches Apple's Metal Feature Set Tables and `wgpu-hal`'s `INDIRECT_DRAW_DISPATCH_SUPPORT`
/// (`Apple3+`, `Mac2`, or `Metal3`; absent on pre-A9 `Apple1`/`Apple2` GPUs).
pub(crate) const fn supports_indirect_first_instance(caps: MetalCapabilities) -> bool {
    caps.apple3 || caps.mac2 || caps.metal3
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

/// Whether `caps` supports the full WebGPU `subgroups` extension (`SUBGROUP`).
///
/// Matches Apple's Metal Feature Set Tables and `wgpu-hal`: SIMD-scoped reductions require
/// `Apple7+` (A14+/M1+), `Mac2`, or `Metal3` (unlike permutes alone, which start at `Apple6`),
/// plus at least [`SUBGROUP_MIN_MSL`] (`2.3`).
pub(crate) const fn supports_subgroup(caps: MetalCapabilities) -> bool {
    (caps.apple7 || caps.mac2 || caps.metal3)
        && crate::msl_version::encode_msl_version(caps.msl_version)
            >= crate::msl_version::encode_msl_version(SUBGROUP_MIN_MSL)
}

/// Returns `(subgroup_min_size, subgroup_max_size)` for a Metal adapter.
///
/// Physical Apple-family GPUs have a fixed 32-wide SIMD-group. Non-Apple and paravirtual Metal
/// GPUs report `4..=64` (minimum quad width up to MSL's 64-bit `simd_vote::vote_t` ballot).
#[cfg_attr(not(any(all(target_vendor = "apple", feature = "metal-backend"), test)), allow(dead_code))]
pub(crate) const fn metal_subgroup_size_range(is_physical_apple_gpu: bool) -> (u32, u32) {
    if is_physical_apple_gpu { (32, 32) } else { (4, 64) }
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

/// Whether `caps` supports `CommandEncoder::write_timestamp` between passes
/// (`TIMESTAMP_QUERY_INSIDE_ENCODERS`): uses `sampleCountersInBuffer:` when `AtBlitBoundary`
/// is supported, or a stage-boundary `MTLBlitPassDescriptor` pass when only `AtStageBoundary`
/// is supported (Apple Silicon).
pub(crate) const fn supports_timestamp_query_inside_encoders(caps: MetalCapabilities) -> bool {
    caps.timestamp_query
}

/// Whether `caps` supports `RenderPass::write_timestamp` and `ComputePass::write_timestamp`
/// (`TIMESTAMP_QUERY_INSIDE_PASSES`): requires stage-boundary timestamps plus both draw-boundary
/// and dispatch-boundary counter sampling (matching `wgpu-hal`'s `INSIDE_WGPU_PASSES`).
pub(crate) const fn supports_timestamp_query_inside_passes(caps: MetalCapabilities) -> bool {
    caps.timestamp_query && caps.timestamp_at_draw_boundary && caps.timestamp_at_dispatch_boundary
}



/// Whether `caps` supports Tier 2 argument-buffer texture binding arrays encoded via Metal 3
/// `-[MTLTexture gpuResourceID]` (`TEXTURE_BINDING_ARRAY` and non-uniform indexing).
pub(crate) const fn supports_texture_binding_array(caps: MetalCapabilities) -> bool {
    caps.argument_buffers_tier2 && caps.metal3
}

/// Computes the exact `crate::types::Features` advertised for a Metal adapter with `caps`.
pub(crate) fn metal_features(caps: MetalCapabilities) -> crate::types::Features {
    let mut features = METAL_FEATURES;
    let bc = supports_texture_compression_bc(caps);
    features.set(crate::types::Features::TIMESTAMP_QUERY, caps.timestamp_query);
    features.set(
        crate::types::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
        supports_timestamp_query_inside_encoders(caps),
    );
    features.set(
        crate::types::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
        supports_timestamp_query_inside_passes(caps),
    );
    features.set(
        crate::types::Features::INDIRECT_FIRST_INSTANCE,
        supports_indirect_first_instance(caps),
    );
    features.set(
        crate::types::Features::PIPELINE_CACHE,
        supports_pipeline_cache(caps),
    );
    features.set(
        crate::types::Features::FLOAT32_FILTERABLE,
        supports_float32_filterable(caps),
    );
    features.set(
        crate::types::Features::RG11B10UFLOAT_RENDERABLE,
        supports_rg11b10ufloat_renderable(caps),
    );
    features.set(crate::types::Features::SHADER_F16, supports_shader_f16(caps));
    features.set(crate::types::Features::SUBGROUP, supports_subgroup(caps));
    features.set(crate::types::Features::TEXTURE_COMPRESSION_BC, bc);
    features.set(crate::types::Features::TEXTURE_COMPRESSION_BC_SLICED_3D, bc);
    features.set(
        crate::types::Features::TEXTURE_COMPRESSION_ETC2,
        supports_texture_compression_etc2(caps),
    );
    features.set(
        crate::types::Features::TEXTURE_COMPRESSION_ASTC,
        supports_texture_compression_astc(caps),
    );
    features.set(
        crate::types::Features::TEXTURE_COMPRESSION_ASTC_HDR,
        supports_texture_compression_astc_hdr(caps),
    );
    features.set(
        crate::types::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
        supports_texture_compression_astc_sliced_3d(caps),
    );
    let tex_array = supports_texture_binding_array(caps);
    features.set(crate::types::Features::TEXTURE_BINDING_ARRAY, tex_array);
    features.set(
        crate::types::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
        tex_array,
    );
    features
}

/// Maximum color render targets per render pass supported by a Metal device with `caps`.
///
/// Matches Apple's Metal Feature Set Tables and `wgpu-hal`: `Apple2+`, `Mac2`, and `Metal3`
/// support 8 (WebGPU core `crate::types::Limits::default().max_color_attachments`); `Apple1` supports 4.
pub(crate) const fn max_color_attachments(caps: MetalCapabilities) -> u32 {
    if caps.apple2 || caps.mac2 || caps.metal3 {
        8
    } else {
        4
    }
}

/// Maximum total render target bytes per sample supported by a Metal device with `apple4`
/// (`supportsFamily(MTLGPUFamily::Apple4)`) and `caps`.
///
/// Matches Apple's Metal Feature Set Tables and `wgpu-hal`: `Apple4+` (all Apple Silicon M-series
/// GPUs) supports 64 bytes (512 bits); `Apple2`/`Apple3` supports 32 bytes (256 bits); non-Apple
/// `Mac2` (Intel/AMD desktop GPUs) supports 128 bytes (`8 * MAX_TARGET_PIXEL_BYTE_COST`);
/// `Apple1` supports 16 bytes (128 bits).
pub(crate) const fn max_color_attachment_bytes_per_sample(
    apple4: bool,
    caps: MetalCapabilities,
) -> u32 {
    if apple4 {
        64
    } else if caps.apple2 {
        32
    } else if caps.mac2 {
        8 * crate::types::TextureFormat::MAX_TARGET_PIXEL_BYTE_COST
    } else {
        16
    }
}

mod compressed;
mod texture_format;

pub(crate) use compressed::{clamp_copy_size_to_mip_virtual, pack_block_rows, validate_compressed_texture};
#[cfg(test)]
pub(crate) use texture_format::texture_format_features;
#[cfg(test)]
pub(crate) use texture_format::{
    is_mapped_texture_format, is_supported_texture_format, is_supported_vertex_format,
};

#[cfg(test)]
mod pipeline_cache_tests;
#[cfg(test)]
#[path = "features_tests.rs"]
mod tests;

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

/// Sample-and-copy-only texture usages (no render/transient attachment or storage binding), used
/// for compressed (BC, ETC2/EAC, ASTC) formats, `Rgb9e5Ufloat`, and `Rg11b10Ufloat` without
/// `RG11B10UFLOAT_RENDERABLE`.
pub(crate) const SAMPLE_AND_COPY_USAGES: wgpu::TextureUsages = wgpu::TextureUsages::COPY_SRC
    .union(wgpu::TextureUsages::COPY_DST)
    .union(wgpu::TextureUsages::TEXTURE_BINDING);

/// Exact texture usages allowed on compressed (BC, ETC2/EAC, ASTC) formats: sample and copy only,
/// never render/transient attachment or storage binding.
pub(crate) const COMPRESSED_TEXTURE_USAGES: wgpu::TextureUsages = SAMPLE_AND_COPY_USAGES;

/// The wgpu features Rune's native Metal backend can offer when the underlying `MTLDevice`
/// supports them: a compositor requesting others draws with wgpu unless the app or
/// `RUNE_GPU_BACKEND` asked for this backend (`crate::backend::wgpu_for`).
///
/// `PIPELINE_STATISTICS_QUERY`, `MULTI_DRAW_INDIRECT_COUNT`, `UNIFORM_BUFFER_BINDING_ARRAYS`,
/// `ACCELERATION_STRUCTURE_BINDING_ARRAY`, `EXPERIMENTAL_RAY_HIT_VERTEX_RETURN`, and
/// `EXPERIMENTAL_RAY_TRACING_PIPELINES` are intentionally excluded (matching `wgpu-hal` 30.0.1
/// on Metal).
pub(crate) const METAL_FEATURES: wgpu::Features = wgpu::Features::TIMESTAMP_QUERY
    .union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
    .union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES)
    .union(wgpu::Features::INDIRECT_FIRST_INSTANCE)
    .union(wgpu::Features::IMMEDIATES)
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::DEPTH_CLIP_CONTROL)
    .union(wgpu::Features::PIPELINE_CACHE)
    .union(wgpu::Features::CLEAR_TEXTURE)
    .union(wgpu::Features::EXTERNAL_TEXTURE)
    .union(wgpu::Features::FLOAT32_FILTERABLE)
    .union(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    .union(wgpu::Features::SHADER_F16)
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ETC2)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_HDR)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D)
    .union(crate::binding_array::METAL_BINDING_ARRAY_FEATURES)
    .union(wgpu::Features::EXPERIMENTAL_RAY_QUERY);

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

/// Whether `caps` supports Metal 3 Tier 2 texture and sampler binding arrays, non-uniform
/// indexing, and partially bound arrays (`wgpu-hal` 30.0.1 parity).
pub(crate) const fn supports_texture_binding_array(caps: MetalCapabilities) -> bool {
    caps.argument_buffers_tier2
        && (caps.apple3 || caps.mac2 || caps.metal3)
        && crate::msl_version::encode_msl_version(caps.msl_version)
            >= crate::msl_version::encode_msl_version(
                crate::binding_array::TEXTURE_BINDING_ARRAY_MIN_MSL,
            )
}

/// Whether `caps` supports Tier 2 buffer binding arrays (`BUFFER_BINDING_ARRAY`, `wgpu-hal`
/// 30.0.1 parity).
pub(crate) const fn supports_buffer_binding_array(caps: MetalCapabilities) -> bool {
    caps.argument_buffers_tier2
        && crate::msl_version::encode_msl_version(caps.msl_version)
            >= crate::msl_version::encode_msl_version(
                crate::binding_array::BUFFER_BINDING_ARRAY_MIN_MSL,
            )
}

/// Whether `caps` supports storage texture and storage buffer binding arrays
/// (`STORAGE_RESOURCE_BINDING_ARRAY`, requiring writable texture arrays on `Apple6+`, `Mac2`, or
/// `Metal3`, matching `wgpu-hal` 30.0.1).
pub(crate) const fn supports_storage_resource_binding_array(caps: MetalCapabilities) -> bool {
    supports_texture_binding_array(caps) && (caps.apple6 || caps.mac2 || caps.metal3)
}

/// Computes the exact `wgpu::Features` advertised for a Metal adapter with `caps`.
pub(crate) fn metal_features(caps: MetalCapabilities) -> wgpu::Features {
    let mut features = METAL_FEATURES;
    let bc = supports_texture_compression_bc(caps);
    features.set(wgpu::Features::TIMESTAMP_QUERY, caps.timestamp_query);
    features.set(
        wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
        supports_timestamp_query_inside_encoders(caps),
    );
    features.set(
        wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
        supports_timestamp_query_inside_passes(caps),
    );
    features.set(
        wgpu::Features::INDIRECT_FIRST_INSTANCE,
        supports_indirect_first_instance(caps),
    );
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
    let tex_array = supports_texture_binding_array(caps);
    features.set(wgpu::Features::TEXTURE_BINDING_ARRAY, tex_array);
    features.set(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING, tex_array);
    features.set(wgpu::Features::STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING, tex_array);
    features.set(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY, tex_array);
    features.set(wgpu::Features::BUFFER_BINDING_ARRAY, supports_buffer_binding_array(caps));
    features.set(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY, supports_storage_resource_binding_array(caps));
    features.set(wgpu::Features::EXPERIMENTAL_RAY_QUERY, crate::ray_query::supports_ray_query(caps));
    features
}

/// Maximum color render targets per render pass supported by a Metal device with `caps`.
///
/// Matches Apple's Metal Feature Set Tables and `wgpu-hal`: `Apple2+`, `Mac2`, and `Metal3`
/// support 8 (WebGPU core `wgpu::Limits::default().max_color_attachments`); `Apple1` supports 4.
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
        8 * wgpu::TextureFormat::MAX_TARGET_PIXEL_BYTE_COST
    } else {
        16
    }
}

/// Whether `format` has a direct `MTLPixelFormat` mapping in `metal::format::try_pixel_format`.
///
/// Matched exhaustively without a wildcard so new upstream `wgpu::TextureFormat` variants fail to
/// compile until audited. `R16Unorm`/`Rg16Unorm`/`Rgba16Unorm` remain mapped for CoreVideo
/// `texture_from_raw` planes, while [`is_supported_texture_format`] gates them out unless
/// `TEXTURE_FORMAT_16BIT_NORM` is offered in [`METAL_FEATURES`].
pub(crate) const fn is_mapped_texture_format(format: wgpu::TextureFormat) -> bool {
    use wgpu::TextureFormat as Tf;
    match format {
        // Core non-feature uncompressed formats (42).
        Tf::R8Unorm
        | Tf::R8Snorm
        | Tf::R8Uint
        | Tf::R8Sint
        | Tf::R16Uint
        | Tf::R16Sint
        | Tf::R16Float
        | Tf::Rg8Unorm
        | Tf::Rg8Snorm
        | Tf::Rg8Uint
        | Tf::Rg8Sint
        | Tf::R32Uint
        | Tf::R32Sint
        | Tf::R32Float
        | Tf::Rg16Uint
        | Tf::Rg16Sint
        | Tf::Rg16Float
        | Tf::Rgba8Unorm
        | Tf::Rgba8UnormSrgb
        | Tf::Rgba8Snorm
        | Tf::Rgba8Uint
        | Tf::Rgba8Sint
        | Tf::Bgra8Unorm
        | Tf::Bgra8UnormSrgb
        | Tf::Rgb9e5Ufloat
        | Tf::Rgb10a2Uint
        | Tf::Rgb10a2Unorm
        | Tf::Rg11b10Ufloat
        | Tf::Rg32Uint
        | Tf::Rg32Sint
        | Tf::Rg32Float
        | Tf::Rgba16Uint
        | Tf::Rgba16Sint
        | Tf::Rgba16Float
        | Tf::Rgba32Uint
        | Tf::Rgba32Sint
        | Tf::Rgba32Float
        | Tf::Stencil8
        | Tf::Depth16Unorm
        | Tf::Depth24Plus
        | Tf::Depth24PlusStencil8
        | Tf::Depth32Float
        // Feature-gated formats mapped to Metal pixel formats.
        | Tf::Depth32FloatStencil8
        | Tf::R16Unorm
        | Tf::Rg16Unorm
        | Tf::Rgba16Unorm
        | Tf::Bc1RgbaUnorm
        | Tf::Bc1RgbaUnormSrgb
        | Tf::Bc2RgbaUnorm
        | Tf::Bc2RgbaUnormSrgb
        | Tf::Bc3RgbaUnorm
        | Tf::Bc3RgbaUnormSrgb
        | Tf::Bc4RUnorm
        | Tf::Bc4RSnorm
        | Tf::Bc5RgUnorm
        | Tf::Bc5RgSnorm
        | Tf::Bc6hRgbUfloat
        | Tf::Bc6hRgbFloat
        | Tf::Bc7RgbaUnorm
        | Tf::Bc7RgbaUnormSrgb
        | Tf::Etc2Rgb8Unorm
        | Tf::Etc2Rgb8UnormSrgb
        | Tf::Etc2Rgb8A1Unorm
        | Tf::Etc2Rgb8A1UnormSrgb
        | Tf::Etc2Rgba8Unorm
        | Tf::Etc2Rgba8UnormSrgb
        | Tf::EacR11Unorm
        | Tf::EacR11Snorm
        | Tf::EacRg11Unorm
        | Tf::EacRg11Snorm
        | Tf::Astc { .. } => true,
        // Unmapped optional/feature-gated formats.
        Tf::R16Snorm | Tf::Rg16Snorm | Tf::Rgba16Snorm | Tf::R64Uint | Tf::NV12 | Tf::P010 => false,
    }
}

/// Whether `format` is supported on a native Metal adapter exposing `adapter_features`.
pub(crate) fn is_supported_texture_format(
    format: wgpu::TextureFormat,
    adapter_features: wgpu::Features,
) -> bool {
    if !is_mapped_texture_format(format) {
        return false;
    }
    let required = format.required_features();
    required.is_empty() || (adapter_features & METAL_FEATURES).contains(required)
}

/// Whether `format` has a direct `MTLVertexFormat` mapping in `metal::format::try_vertex_format`.
///
/// All 41 non-`Float64` WebGPU core vertex formats are supported; Metal has no 64-bit float
/// vertex attribute format (`VERTEX_ATTRIBUTE_64BIT`).
#[cfg(test)]
pub(crate) const fn is_supported_vertex_format(format: wgpu::VertexFormat) -> bool {
    use wgpu::VertexFormat as Vf;
    match format {
        Vf::Unorm8
        | Vf::Snorm8
        | Vf::Uint8
        | Vf::Sint8
        | Vf::Unorm8x2
        | Vf::Snorm8x2
        | Vf::Uint8x2
        | Vf::Sint8x2
        | Vf::Unorm8x4
        | Vf::Snorm8x4
        | Vf::Uint8x4
        | Vf::Sint8x4
        | Vf::Unorm16
        | Vf::Snorm16
        | Vf::Uint16
        | Vf::Sint16
        | Vf::Float16
        | Vf::Unorm16x2
        | Vf::Snorm16x2
        | Vf::Uint16x2
        | Vf::Sint16x2
        | Vf::Float16x2
        | Vf::Unorm16x4
        | Vf::Snorm16x4
        | Vf::Uint16x4
        | Vf::Sint16x4
        | Vf::Float16x4
        | Vf::Uint32
        | Vf::Sint32
        | Vf::Float32
        | Vf::Uint32x2
        | Vf::Sint32x2
        | Vf::Float32x2
        | Vf::Uint32x3
        | Vf::Sint32x3
        | Vf::Float32x3
        | Vf::Uint32x4
        | Vf::Sint32x4
        | Vf::Float32x4
        | Vf::Unorm10_10_10_2
        | Vf::Unorm8x4Bgra => true,
        Vf::Float64 | Vf::Float64x2 | Vf::Float64x3 | Vf::Float64x4 => false,
    }
}

/// Computes `wgpu::TextureFormatFeatures` for `format` on a Metal adapter exposing
/// `adapter_features` and `samples`.
///
/// Unmapped formats and formats whose required `wgpu::Features` are absent from
/// `adapter_features & METAL_FEATURES` return empty usages and flags so compositors can query
/// adapter capabilities without crashing. Compressed formats (BC, ETC2/EAC, ASTC) and
/// `Rgb9e5Ufloat` are strictly sample/filter/copy-only (never `RENDER_ATTACHMENT`,
/// `TRANSIENT_ATTACHMENT`, `STORAGE_BINDING`, `BLENDABLE`, or `MULTISAMPLE_*`).
pub(crate) fn texture_format_features(
    format: wgpu::TextureFormat,
    adapter_features: wgpu::Features,
    samples: SampleCounts,
) -> wgpu::TextureFormatFeatures {
    use wgpu::{TextureFormat as Tf, TextureFormatFeatureFlags as F, TextureUsages as U};
    let empty = wgpu::TextureFormatFeatures {
        allowed_usages: U::empty(),
        flags: F::empty(),
    };
    if !is_supported_texture_format(format, adapter_features) {
        return empty;
    }
    let mut msaa = F::empty();
    if samples.x2 {
        msaa |= F::MULTISAMPLE_X2;
    }
    if samples.x4 {
        msaa |= F::MULTISAMPLE_X4;
    }
    if samples.x8 {
        msaa |= F::MULTISAMPLE_X8;
    }
    let attachment = SAMPLE_AND_COPY_USAGES | U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT;
    let attachment_storage = attachment | U::STORAGE_BINDING;
    let s_ro_wo = F::STORAGE_READ_ONLY | F::STORAGE_WRITE_ONLY;
    let s_all = s_ro_wo | F::STORAGE_READ_WRITE;
    let filter_blend_resolve = F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE;
    let f32_filter = if adapter_features.contains(wgpu::Features::FLOAT32_FILTERABLE) {
        F::FILTERABLE
    } else {
        F::empty()
    };
    let (allowed_usages, flags) = match format {
        // Compressed formats and Rgb9e5Ufloat: strictly sample, filter, and copy only.
        Tf::Rgb9e5Ufloat
        | Tf::Bc1RgbaUnorm
        | Tf::Bc1RgbaUnormSrgb
        | Tf::Bc2RgbaUnorm
        | Tf::Bc2RgbaUnormSrgb
        | Tf::Bc3RgbaUnorm
        | Tf::Bc3RgbaUnormSrgb
        | Tf::Bc4RUnorm
        | Tf::Bc4RSnorm
        | Tf::Bc5RgUnorm
        | Tf::Bc5RgSnorm
        | Tf::Bc6hRgbUfloat
        | Tf::Bc6hRgbFloat
        | Tf::Bc7RgbaUnorm
        | Tf::Bc7RgbaUnormSrgb
        | Tf::Etc2Rgb8Unorm
        | Tf::Etc2Rgb8UnormSrgb
        | Tf::Etc2Rgb8A1Unorm
        | Tf::Etc2Rgb8A1UnormSrgb
        | Tf::Etc2Rgba8Unorm
        | Tf::Etc2Rgba8UnormSrgb
        | Tf::EacR11Unorm
        | Tf::EacR11Snorm
        | Tf::EacRg11Unorm
        | Tf::EacRg11Snorm
        | Tf::Astc { .. } => (SAMPLE_AND_COPY_USAGES, F::FILTERABLE),
        // Depth and stencil formats: attachment + sample/copy + MSAA, never storage or blendable.
        Tf::Stencil8
        | Tf::Depth16Unorm
        | Tf::Depth24Plus
        | Tf::Depth24PlusStencil8
        | Tf::Depth32Float
        | Tf::Depth32FloatStencil8 => (attachment, msaa),
        // sRGB and Rgb10a2Unorm: renderable, filterable, blendable, MSAA-resolvable, no storage.
        Tf::Rgba8UnormSrgb | Tf::Bgra8UnormSrgb | Tf::Rgb10a2Unorm => {
            (attachment, filter_blend_resolve | msaa)
        }
        // Rgb10a2Uint: renderable integer format with MSAA, no storage (unwritable on Apple1/2).
        Tf::Rgb10a2Uint => (attachment, msaa),
        // Rg11b10Ufloat: always filterable; render/blend/MSAA/storage gated on feature.
        Tf::Rg11b10Ufloat => {
            if adapter_features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) {
                (attachment_storage, filter_blend_resolve | s_ro_wo | msaa)
            } else {
                (SAMPLE_AND_COPY_USAGES, F::FILTERABLE)
            }
        }
        // 32-bit float formats: filtering gated on FLOAT32_FILTERABLE; R32Float supports read-write.
        Tf::R32Float => (attachment_storage, f32_filter | s_all | msaa),
        Tf::Rg32Float | Tf::Rgba32Float => (attachment_storage, f32_filter | s_ro_wo | msaa),
        // 32-bit single-channel integers: guaranteed read-write storage on WebGPU core / Metal Tier 1.
        Tf::R32Uint | Tf::R32Sint => (attachment_storage, s_all | msaa),
        // Remaining integer color formats: non-filterable, non-blendable, storage + MSAA.
        Tf::R8Uint
        | Tf::R8Sint
        | Tf::Rg8Uint
        | Tf::Rg8Sint
        | Tf::Rgba8Uint
        | Tf::Rgba8Sint
        | Tf::R16Uint
        | Tf::R16Sint
        | Tf::Rg16Uint
        | Tf::Rg16Sint
        | Tf::Rgba16Uint
        | Tf::Rgba16Sint
        | Tf::Rg32Uint
        | Tf::Rg32Sint
        | Tf::Rgba32Uint
        | Tf::Rgba32Sint => (attachment_storage, s_ro_wo | msaa),
        // Normalized 8-bit and 16-bit float color formats: full Metal capabilities.
        Tf::R8Unorm
        | Tf::R8Snorm
        | Tf::Rg8Unorm
        | Tf::Rg8Snorm
        | Tf::Rgba8Unorm
        | Tf::Rgba8Snorm
        | Tf::Bgra8Unorm
        | Tf::R16Float
        | Tf::Rg16Float
        | Tf::Rgba16Float => (attachment_storage, filter_blend_resolve | s_ro_wo | msaa),
        // Excluded above by `is_supported_texture_format`.
        Tf::R16Unorm
        | Tf::R16Snorm
        | Tf::Rg16Unorm
        | Tf::Rg16Snorm
        | Tf::Rgba16Unorm
        | Tf::Rgba16Snorm
        | Tf::R64Uint
        | Tf::NV12
        | Tf::P010 => return empty,
    };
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

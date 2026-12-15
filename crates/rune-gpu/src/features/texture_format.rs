use super::{METAL_FEATURES, SAMPLE_AND_COPY_USAGES, SampleCounts};

/// Whether `format` has a direct `MTLPixelFormat` mapping in `metal::format::try_pixel_format`.
///
/// Backed by the exhaustive [`crate::mipmap::classify_texture_format`] table so new upstream
/// `wgpu::TextureFormat` variants fail to compile until audited. `R16Unorm`/`Rg16Unorm`/
/// `Rgba16Unorm` remain mapped for CoreVideo `texture_from_raw` planes, while
/// [`is_supported_texture_format`] gates them out unless `TEXTURE_FORMAT_16BIT_NORM` is offered in
/// [`METAL_FEATURES`].
pub(crate) const fn is_mapped_texture_format(format: wgpu::TextureFormat) -> bool {
    use crate::mipmap::TextureFormatClass as C;
    #[cfg(wgpu_backend)]
    let class = crate::mipmap::classify_texture_format(format);
    #[cfg(not(wgpu_backend))]
    let class = crate::mipmap::classify_wgpu_texture_format(format);
    match class {
        C::ColorLinearFull
        | C::Rgb10a2Unorm
        | C::ColorSrgb
        | C::Rg11b10Ufloat
        | C::Float32Single
        | C::Float32Multi
        | C::Int32Single
        | C::IntColor
        | C::Rgb10a2Uint
        | C::DepthStencil
        | C::SampleCopyFilter
        | C::Norm16Unorm => true,
        C::Norm16Snorm | C::UnmappedOther => false,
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
    use crate::mipmap::TextureFormatClass as C;
    use wgpu::{TextureFormatFeatureFlags as F, TextureUsages as U};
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
    #[cfg(wgpu_backend)]
    let class = crate::mipmap::classify_texture_format(format);
    #[cfg(not(wgpu_backend))]
    let class = crate::mipmap::classify_wgpu_texture_format(format);
    let (allowed_usages, flags) = match class {
        // Compressed formats and Rgb9e5Ufloat: strictly sample, filter, and copy only.
        C::SampleCopyFilter => (SAMPLE_AND_COPY_USAGES, F::FILTERABLE),
        // Depth/stencil and Rgb10a2Uint: attachment + sample/copy + MSAA, never storage or blend.
        C::DepthStencil | C::Rgb10a2Uint => (attachment, msaa),
        // sRGB and Rgb10a2Unorm: renderable, filterable, blendable, MSAA-resolvable, no storage.
        C::ColorSrgb | C::Rgb10a2Unorm => (attachment, filter_blend_resolve | msaa),
        // Rg11b10Ufloat: always filterable; render/blend/MSAA/storage gated on feature.
        C::Rg11b10Ufloat => {
            if adapter_features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) {
                (attachment_storage, filter_blend_resolve | s_ro_wo | msaa)
            } else {
                (SAMPLE_AND_COPY_USAGES, F::FILTERABLE)
            }
        }
        // 32-bit float formats: filtering gated on FLOAT32_FILTERABLE; R32Float supports read-write.
        C::Float32Single => (attachment_storage, f32_filter | s_all | msaa),
        C::Float32Multi => (attachment_storage, f32_filter | s_ro_wo | msaa),
        // 32-bit single-channel integers: guaranteed read-write storage on WebGPU core / Metal Tier 1.
        C::Int32Single => (attachment_storage, s_all | msaa),
        // Remaining integer color formats: non-filterable, non-blendable, storage + MSAA.
        C::IntColor => (attachment_storage, s_ro_wo | msaa),
        // Normalized 8-bit and 16-bit float color formats: full Metal capabilities.
        C::ColorLinearFull => (attachment_storage, filter_blend_resolve | s_ro_wo | msaa),
        // Excluded above by `is_supported_texture_format`.
        C::Norm16Unorm | C::Norm16Snorm | C::UnmappedOther => return empty,
    };
    wgpu::TextureFormatFeatures {
        allowed_usages,
        flags,
    }
}

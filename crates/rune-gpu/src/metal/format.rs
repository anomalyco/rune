//! Fallible exhaustive mappings from `wgpu::TextureFormat` (all 42 WebGPU core formats plus
//! `Depth32FloatStencil8`, 16-bit unorm CoreVideo planes, and BC1–BC7 / ETC2/EAC / ASTC
//! compressed formats) to `objc2_metal::MTLPixelFormat`, and from `wgpu::VertexFormat` (all 41
//! non-`Float64` WebGPU core vertex formats) to `objc2_metal::MTLVertexFormat`.

use objc2_metal::{MTLPixelFormat, MTLVertexFormat};

/// Maps `format` to its `MTLPixelFormat`, or `None` when Rune's native Metal backend does not
/// implement `format`.
///
/// Matched exhaustively without a wildcard so new upstream `wgpu::TextureFormat` variants fail to
/// compile until audited.
pub(crate) fn try_pixel_format(format: wgpu::TextureFormat) -> Option<MTLPixelFormat> {
    use MTLPixelFormat as M;
    use wgpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F};
    let mapped = match format {
        // Normal 8-bit formats.
        F::R8Unorm => M::R8Unorm,
        F::R8Snorm => M::R8Snorm,
        F::R8Uint => M::R8Uint,
        F::R8Sint => M::R8Sint,
        // Normal 16-bit formats.
        F::R16Unorm => M::R16Unorm,
        F::R16Uint => M::R16Uint,
        F::R16Sint => M::R16Sint,
        F::R16Float => M::R16Float,
        F::Rg8Unorm => M::RG8Unorm,
        F::Rg8Snorm => M::RG8Snorm,
        F::Rg8Uint => M::RG8Uint,
        F::Rg8Sint => M::RG8Sint,
        // Normal 32-bit formats.
        F::R32Uint => M::R32Uint,
        F::R32Sint => M::R32Sint,
        F::R32Float => M::R32Float,
        F::Rg16Unorm => M::RG16Unorm,
        F::Rg16Uint => M::RG16Uint,
        F::Rg16Sint => M::RG16Sint,
        F::Rg16Float => M::RG16Float,
        F::Rgba8Unorm => M::RGBA8Unorm,
        F::Rgba8UnormSrgb => M::RGBA8Unorm_sRGB,
        F::Rgba8Snorm => M::RGBA8Snorm,
        F::Rgba8Uint => M::RGBA8Uint,
        F::Rgba8Sint => M::RGBA8Sint,
        F::Bgra8Unorm => M::BGRA8Unorm,
        F::Bgra8UnormSrgb => M::BGRA8Unorm_sRGB,
        // Packed 32-bit formats.
        F::Rgb9e5Ufloat => M::RGB9E5Float,
        F::Rgb10a2Uint => M::RGB10A2Uint,
        F::Rgb10a2Unorm => M::RGB10A2Unorm,
        F::Rg11b10Ufloat => M::RG11B10Float,
        // Normal 64-bit formats.
        F::Rg32Uint => M::RG32Uint,
        F::Rg32Sint => M::RG32Sint,
        F::Rg32Float => M::RG32Float,
        F::Rgba16Unorm => M::RGBA16Unorm,
        F::Rgba16Uint => M::RGBA16Uint,
        F::Rgba16Sint => M::RGBA16Sint,
        F::Rgba16Float => M::RGBA16Float,
        // Normal 128-bit formats.
        F::Rgba32Uint => M::RGBA32Uint,
        F::Rgba32Sint => M::RGBA32Sint,
        F::Rgba32Float => M::RGBA32Float,
        // Depth and stencil formats.
        F::Stencil8 => M::Stencil8,
        F::Depth16Unorm => M::Depth16Unorm,
        F::Depth24Plus => M::Depth32Float,
        F::Depth24PlusStencil8 => M::Depth32Float_Stencil8,
        F::Depth32Float => M::Depth32Float,
        F::Depth32FloatStencil8 => M::Depth32Float_Stencil8,
        // Compressed formats (BC1–BC7, ETC2/EAC, ASTC).
        F::Bc1RgbaUnorm => M::BC1_RGBA,
        F::Bc1RgbaUnormSrgb => M::BC1_RGBA_sRGB,
        F::Bc2RgbaUnorm => M::BC2_RGBA,
        F::Bc2RgbaUnormSrgb => M::BC2_RGBA_sRGB,
        F::Bc3RgbaUnorm => M::BC3_RGBA,
        F::Bc3RgbaUnormSrgb => M::BC3_RGBA_sRGB,
        F::Bc4RUnorm => M::BC4_RUnorm,
        F::Bc4RSnorm => M::BC4_RSnorm,
        F::Bc5RgUnorm => M::BC5_RGUnorm,
        F::Bc5RgSnorm => M::BC5_RGSnorm,
        F::Bc6hRgbUfloat => M::BC6H_RGBUfloat,
        F::Bc6hRgbFloat => M::BC6H_RGBFloat,
        F::Bc7RgbaUnorm => M::BC7_RGBAUnorm,
        F::Bc7RgbaUnormSrgb => M::BC7_RGBAUnorm_sRGB,
        F::Etc2Rgb8Unorm => M::ETC2_RGB8,
        F::Etc2Rgb8UnormSrgb => M::ETC2_RGB8_sRGB,
        F::Etc2Rgb8A1Unorm => M::ETC2_RGB8A1,
        F::Etc2Rgb8A1UnormSrgb => M::ETC2_RGB8A1_sRGB,
        F::Etc2Rgba8Unorm => M::EAC_RGBA8,
        F::Etc2Rgba8UnormSrgb => M::EAC_RGBA8_sRGB,
        F::EacR11Unorm => M::EAC_R11Unorm,
        F::EacR11Snorm => M::EAC_R11Snorm,
        F::EacRg11Unorm => M::EAC_RG11Unorm,
        F::EacRg11Snorm => M::EAC_RG11Snorm,
        F::Astc { block, channel } => match channel {
            C::Unorm => match block {
                B::B4x4 => M::ASTC_4x4_LDR,
                B::B5x4 => M::ASTC_5x4_LDR,
                B::B5x5 => M::ASTC_5x5_LDR,
                B::B6x5 => M::ASTC_6x5_LDR,
                B::B6x6 => M::ASTC_6x6_LDR,
                B::B8x5 => M::ASTC_8x5_LDR,
                B::B8x6 => M::ASTC_8x6_LDR,
                B::B8x8 => M::ASTC_8x8_LDR,
                B::B10x5 => M::ASTC_10x5_LDR,
                B::B10x6 => M::ASTC_10x6_LDR,
                B::B10x8 => M::ASTC_10x8_LDR,
                B::B10x10 => M::ASTC_10x10_LDR,
                B::B12x10 => M::ASTC_12x10_LDR,
                B::B12x12 => M::ASTC_12x12_LDR,
            },
            C::UnormSrgb => match block {
                B::B4x4 => M::ASTC_4x4_sRGB,
                B::B5x4 => M::ASTC_5x4_sRGB,
                B::B5x5 => M::ASTC_5x5_sRGB,
                B::B6x5 => M::ASTC_6x5_sRGB,
                B::B6x6 => M::ASTC_6x6_sRGB,
                B::B8x5 => M::ASTC_8x5_sRGB,
                B::B8x6 => M::ASTC_8x6_sRGB,
                B::B8x8 => M::ASTC_8x8_sRGB,
                B::B10x5 => M::ASTC_10x5_sRGB,
                B::B10x6 => M::ASTC_10x6_sRGB,
                B::B10x8 => M::ASTC_10x8_sRGB,
                B::B10x10 => M::ASTC_10x10_sRGB,
                B::B12x10 => M::ASTC_12x10_sRGB,
                B::B12x12 => M::ASTC_12x12_sRGB,
            },
            C::Hdr => match block {
                B::B4x4 => M::ASTC_4x4_HDR,
                B::B5x4 => M::ASTC_5x4_HDR,
                B::B5x5 => M::ASTC_5x5_HDR,
                B::B6x5 => M::ASTC_6x5_HDR,
                B::B6x6 => M::ASTC_6x6_HDR,
                B::B8x5 => M::ASTC_8x5_HDR,
                B::B8x6 => M::ASTC_8x6_HDR,
                B::B8x8 => M::ASTC_8x8_HDR,
                B::B10x5 => M::ASTC_10x5_HDR,
                B::B10x6 => M::ASTC_10x6_HDR,
                B::B10x8 => M::ASTC_10x8_HDR,
                B::B10x10 => M::ASTC_10x10_HDR,
                B::B12x10 => M::ASTC_12x10_HDR,
                B::B12x12 => M::ASTC_12x12_HDR,
            },
        },
        // Unmapped optional/feature-gated formats.
        F::R16Snorm | F::Rg16Snorm | F::Rgba16Snorm | F::R64Uint | F::NV12 | F::P010 => return None,
    };
    Some(mapped)
}

/// Maps a compact 4-byte extended-range wide-color format to its `MTLPixelFormat`.
pub(crate) const fn compact_pixel_format(
    format: crate::CompactWideColorFormat,
) -> MTLPixelFormat {
    match format {
        crate::CompactWideColorFormat::Bgr10XrSrgb => MTLPixelFormat::BGR10_XR_sRGB,
        crate::CompactWideColorFormat::Bgr10Xr => MTLPixelFormat::BGR10_XR,
    }
}

/// Identifies a compact 4-byte extended-range `MTLPixelFormat` (`BGR10_XR` / `BGR10_XR_sRGB`).
pub(crate) const fn compact_format_of_mtl(
    format: MTLPixelFormat,
) -> Option<crate::CompactWideColorFormat> {
    match format {
        MTLPixelFormat::BGR10_XR_sRGB => Some(crate::CompactWideColorFormat::Bgr10XrSrgb),
        MTLPixelFormat::BGR10_XR => Some(crate::CompactWideColorFormat::Bgr10Xr),
        _ => None,
    }
}

/// Maps `format` to its `MTLVertexFormat`, or `None` when Metal has no hardware vertex format for
/// it (`Float64*`, which require `wgpu::Features::VERTEX_ATTRIBUTE_64BIT`).
///
/// Matched exhaustively without a wildcard so new upstream `wgpu::VertexFormat` variants fail to
/// compile until audited.
pub(crate) fn try_vertex_format(format: wgpu::VertexFormat) -> Option<MTLVertexFormat> {
    use MTLVertexFormat as M;
    use wgpu::VertexFormat as V;
    let mapped = match format {
        V::Unorm8 => M::UCharNormalized,
        V::Snorm8 => M::CharNormalized,
        V::Uint8 => M::UChar,
        V::Sint8 => M::Char,
        V::Unorm8x2 => M::UChar2Normalized,
        V::Snorm8x2 => M::Char2Normalized,
        V::Uint8x2 => M::UChar2,
        V::Sint8x2 => M::Char2,
        V::Unorm8x4 => M::UChar4Normalized,
        V::Snorm8x4 => M::Char4Normalized,
        V::Uint8x4 => M::UChar4,
        V::Sint8x4 => M::Char4,
        V::Unorm16 => M::UShortNormalized,
        V::Snorm16 => M::ShortNormalized,
        V::Uint16 => M::UShort,
        V::Sint16 => M::Short,
        V::Float16 => M::Half,
        V::Unorm16x2 => M::UShort2Normalized,
        V::Snorm16x2 => M::Short2Normalized,
        V::Uint16x2 => M::UShort2,
        V::Sint16x2 => M::Short2,
        V::Float16x2 => M::Half2,
        V::Unorm16x4 => M::UShort4Normalized,
        V::Snorm16x4 => M::Short4Normalized,
        V::Uint16x4 => M::UShort4,
        V::Sint16x4 => M::Short4,
        V::Float16x4 => M::Half4,
        V::Uint32 => M::UInt,
        V::Sint32 => M::Int,
        V::Float32 => M::Float,
        V::Uint32x2 => M::UInt2,
        V::Sint32x2 => M::Int2,
        V::Float32x2 => M::Float2,
        V::Uint32x3 => M::UInt3,
        V::Sint32x3 => M::Int3,
        V::Float32x3 => M::Float3,
        V::Uint32x4 => M::UInt4,
        V::Sint32x4 => M::Int4,
        V::Float32x4 => M::Float4,
        V::Unorm10_10_10_2 => M::UInt1010102Normalized,
        V::Unorm8x4Bgra => M::UChar4Normalized_BGRA,
        V::Float64 | V::Float64x2 | V::Float64x3 | V::Float64x4 => return None,
    };
    Some(mapped)
}

/// Metal pixel format for a texture view over a texture of `texture_format`, or `None` when the
/// requested format or aspect is unsupported.
///
/// Combined depth-stencil formats use `X32_Stencil8` for stencil-only views and keep
/// `Depth32Float_Stencil8` for depth-only views (Metal forbids aliasing combined depth-stencil
/// textures to `Depth32Float`).
pub(super) fn try_view_pixel_format(
    texture_format: wgpu::TextureFormat,
    view_format: Option<wgpu::TextureFormat>,
    aspect: wgpu::TextureAspect,
) -> Option<MTLPixelFormat> {
    if texture_format.is_combined_depth_stencil_format() {
        return match aspect {
            wgpu::TextureAspect::StencilOnly => Some(MTLPixelFormat::X32_Stencil8),
            wgpu::TextureAspect::DepthOnly | wgpu::TextureAspect::All => {
                try_pixel_format(texture_format)
            }
            _ => None,
        };
    }
    try_pixel_format(view_format.unwrap_or(texture_format))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use objc2_metal::{MTLPixelFormat as M, MTLVertexFormat as MV};
    use wgpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F, VertexFormat as V};

    use super::{try_pixel_format, try_vertex_format};
    use crate::features::{is_mapped_texture_format, is_supported_vertex_format};

    #[test]
    fn all_core_texture_formats_and_unmapped_formats_match_table() {
        let core = [
            (F::R8Unorm, M::R8Unorm),
            (F::R8Snorm, M::R8Snorm),
            (F::R8Uint, M::R8Uint),
            (F::R8Sint, M::R8Sint),
            (F::R16Uint, M::R16Uint),
            (F::R16Sint, M::R16Sint),
            (F::R16Float, M::R16Float),
            (F::Rg8Unorm, M::RG8Unorm),
            (F::Rg8Snorm, M::RG8Snorm),
            (F::Rg8Uint, M::RG8Uint),
            (F::Rg8Sint, M::RG8Sint),
            (F::R32Uint, M::R32Uint),
            (F::R32Sint, M::R32Sint),
            (F::R32Float, M::R32Float),
            (F::Rg16Uint, M::RG16Uint),
            (F::Rg16Sint, M::RG16Sint),
            (F::Rg16Float, M::RG16Float),
            (F::Rgba8Unorm, M::RGBA8Unorm),
            (F::Rgba8UnormSrgb, M::RGBA8Unorm_sRGB),
            (F::Rgba8Snorm, M::RGBA8Snorm),
            (F::Rgba8Uint, M::RGBA8Uint),
            (F::Rgba8Sint, M::RGBA8Sint),
            (F::Bgra8Unorm, M::BGRA8Unorm),
            (F::Bgra8UnormSrgb, M::BGRA8Unorm_sRGB),
            (F::Rgb9e5Ufloat, M::RGB9E5Float),
            (F::Rgb10a2Uint, M::RGB10A2Uint),
            (F::Rgb10a2Unorm, M::RGB10A2Unorm),
            (F::Rg11b10Ufloat, M::RG11B10Float),
            (F::Rg32Uint, M::RG32Uint),
            (F::Rg32Sint, M::RG32Sint),
            (F::Rg32Float, M::RG32Float),
            (F::Rgba16Uint, M::RGBA16Uint),
            (F::Rgba16Sint, M::RGBA16Sint),
            (F::Rgba16Float, M::RGBA16Float),
            (F::Rgba32Uint, M::RGBA32Uint),
            (F::Rgba32Sint, M::RGBA32Sint),
            (F::Rgba32Float, M::RGBA32Float),
            (F::Stencil8, M::Stencil8),
            (F::Depth16Unorm, M::Depth16Unorm),
            (F::Depth24Plus, M::Depth32Float),
            (F::Depth24PlusStencil8, M::Depth32Float_Stencil8),
            (F::Depth32Float, M::Depth32Float),
        ];
        assert_eq!(core.len(), 42);
        for (fmt, expected) in core {
            assert!(fmt.required_features().is_empty(), "{fmt:?} must be core");
            assert_eq!(try_pixel_format(fmt), Some(expected), "{fmt:?}");
            assert!(is_mapped_texture_format(fmt), "{fmt:?}");
        }
        // Extra mapped optional formats (CoreVideo planes + Depth32FloatStencil8).
        for (fmt, expected) in [
            (F::Depth32FloatStencil8, M::Depth32Float_Stencil8),
            (F::R16Unorm, M::R16Unorm),
            (F::Rg16Unorm, M::RG16Unorm),
            (F::Rgba16Unorm, M::RGBA16Unorm),
        ] {
            assert_eq!(try_pixel_format(fmt), Some(expected), "{fmt:?}");
            assert!(is_mapped_texture_format(fmt), "{fmt:?}");
        }
        // Unmapped optional formats always return None and agree with is_mapped_texture_format.
        for fmt in [F::R16Snorm, F::Rg16Snorm, F::Rgba16Snorm, F::R64Uint, F::NV12, F::P010] {
            assert!(!fmt.required_features().is_empty(), "{fmt:?} must require a feature");
            assert_eq!(try_pixel_format(fmt), None, "{fmt:?}");
            assert!(!is_mapped_texture_format(fmt), "{fmt:?}");
        }
    }

    #[test]
    fn all_vertex_formats_map_to_distinct_metal_formats_except_float64() {
        let supported = [
            (V::Unorm8, MV::UCharNormalized),
            (V::Snorm8, MV::CharNormalized),
            (V::Uint8, MV::UChar),
            (V::Sint8, MV::Char),
            (V::Unorm8x2, MV::UChar2Normalized),
            (V::Snorm8x2, MV::Char2Normalized),
            (V::Uint8x2, MV::UChar2),
            (V::Sint8x2, MV::Char2),
            (V::Unorm8x4, MV::UChar4Normalized),
            (V::Snorm8x4, MV::Char4Normalized),
            (V::Uint8x4, MV::UChar4),
            (V::Sint8x4, MV::Char4),
            (V::Unorm16, MV::UShortNormalized),
            (V::Snorm16, MV::ShortNormalized),
            (V::Uint16, MV::UShort),
            (V::Sint16, MV::Short),
            (V::Float16, MV::Half),
            (V::Unorm16x2, MV::UShort2Normalized),
            (V::Snorm16x2, MV::Short2Normalized),
            (V::Uint16x2, MV::UShort2),
            (V::Sint16x2, MV::Short2),
            (V::Float16x2, MV::Half2),
            (V::Unorm16x4, MV::UShort4Normalized),
            (V::Snorm16x4, MV::Short4Normalized),
            (V::Uint16x4, MV::UShort4),
            (V::Sint16x4, MV::Short4),
            (V::Float16x4, MV::Half4),
            (V::Uint32, MV::UInt),
            (V::Sint32, MV::Int),
            (V::Float32, MV::Float),
            (V::Uint32x2, MV::UInt2),
            (V::Sint32x2, MV::Int2),
            (V::Float32x2, MV::Float2),
            (V::Uint32x3, MV::UInt3),
            (V::Sint32x3, MV::Int3),
            (V::Float32x3, MV::Float3),
            (V::Uint32x4, MV::UInt4),
            (V::Sint32x4, MV::Int4),
            (V::Float32x4, MV::Float4),
            (V::Unorm10_10_10_2, MV::UInt1010102Normalized),
            (V::Unorm8x4Bgra, MV::UChar4Normalized_BGRA),
        ];
        assert_eq!(supported.len(), 41);
        let mut seen = HashSet::new();
        for (fmt, expected) in supported {
            assert_eq!(try_vertex_format(fmt), Some(expected), "{fmt:?}");
            assert!(is_supported_vertex_format(fmt), "{fmt:?}");
            assert!(seen.insert(expected.0), "duplicate MTLVertexFormat for {fmt:?}");
        }
        for fmt in [V::Float64, V::Float64x2, V::Float64x3, V::Float64x4] {
            assert_eq!(try_vertex_format(fmt), None, "{fmt:?}");
            assert!(!is_supported_vertex_format(fmt), "{fmt:?}");
        }
    }

    #[test]
    fn all_compressed_formats_map_to_distinct_metal_pixel_formats() {
        let mut formats = vec![
            (F::Bc1RgbaUnorm, M::BC1_RGBA),
            (F::Bc1RgbaUnormSrgb, M::BC1_RGBA_sRGB),
            (F::Bc2RgbaUnorm, M::BC2_RGBA),
            (F::Bc2RgbaUnormSrgb, M::BC2_RGBA_sRGB),
            (F::Bc3RgbaUnorm, M::BC3_RGBA),
            (F::Bc3RgbaUnormSrgb, M::BC3_RGBA_sRGB),
            (F::Bc4RUnorm, M::BC4_RUnorm),
            (F::Bc4RSnorm, M::BC4_RSnorm),
            (F::Bc5RgUnorm, M::BC5_RGUnorm),
            (F::Bc5RgSnorm, M::BC5_RGSnorm),
            (F::Bc6hRgbUfloat, M::BC6H_RGBUfloat),
            (F::Bc6hRgbFloat, M::BC6H_RGBFloat),
            (F::Bc7RgbaUnorm, M::BC7_RGBAUnorm),
            (F::Bc7RgbaUnormSrgb, M::BC7_RGBAUnorm_sRGB),
            (F::Etc2Rgb8Unorm, M::ETC2_RGB8),
            (F::Etc2Rgb8UnormSrgb, M::ETC2_RGB8_sRGB),
            (F::Etc2Rgb8A1Unorm, M::ETC2_RGB8A1),
            (F::Etc2Rgb8A1UnormSrgb, M::ETC2_RGB8A1_sRGB),
            (F::Etc2Rgba8Unorm, M::EAC_RGBA8),
            (F::Etc2Rgba8UnormSrgb, M::EAC_RGBA8_sRGB),
            (F::EacR11Unorm, M::EAC_R11Unorm),
            (F::EacR11Snorm, M::EAC_R11Snorm),
            (F::EacRg11Unorm, M::EAC_RG11Unorm),
            (F::EacRg11Snorm, M::EAC_RG11Snorm),
        ];
        let astc_blocks = [
            (B::B4x4, M::ASTC_4x4_LDR, M::ASTC_4x4_sRGB, M::ASTC_4x4_HDR),
            (B::B5x4, M::ASTC_5x4_LDR, M::ASTC_5x4_sRGB, M::ASTC_5x4_HDR),
            (B::B5x5, M::ASTC_5x5_LDR, M::ASTC_5x5_sRGB, M::ASTC_5x5_HDR),
            (B::B6x5, M::ASTC_6x5_LDR, M::ASTC_6x5_sRGB, M::ASTC_6x5_HDR),
            (B::B6x6, M::ASTC_6x6_LDR, M::ASTC_6x6_sRGB, M::ASTC_6x6_HDR),
            (B::B8x5, M::ASTC_8x5_LDR, M::ASTC_8x5_sRGB, M::ASTC_8x5_HDR),
            (B::B8x6, M::ASTC_8x6_LDR, M::ASTC_8x6_sRGB, M::ASTC_8x6_HDR),
            (B::B8x8, M::ASTC_8x8_LDR, M::ASTC_8x8_sRGB, M::ASTC_8x8_HDR),
            (B::B10x5, M::ASTC_10x5_LDR, M::ASTC_10x5_sRGB, M::ASTC_10x5_HDR),
            (B::B10x6, M::ASTC_10x6_LDR, M::ASTC_10x6_sRGB, M::ASTC_10x6_HDR),
            (B::B10x8, M::ASTC_10x8_LDR, M::ASTC_10x8_sRGB, M::ASTC_10x8_HDR),
            (B::B10x10, M::ASTC_10x10_LDR, M::ASTC_10x10_sRGB, M::ASTC_10x10_HDR),
            (B::B12x10, M::ASTC_12x10_LDR, M::ASTC_12x10_sRGB, M::ASTC_12x10_HDR),
            (B::B12x12, M::ASTC_12x12_LDR, M::ASTC_12x12_sRGB, M::ASTC_12x12_HDR),
        ];
        for (block, ldr, srgb, hdr) in astc_blocks {
            formats.push((F::Astc { block, channel: C::Unorm }, ldr));
            formats.push((F::Astc { block, channel: C::UnormSrgb }, srgb));
            formats.push((F::Astc { block, channel: C::Hdr }, hdr));
        }
        assert_eq!(formats.len(), 66);
        let mut seen = HashSet::new();
        for (wgpu_fmt, expected_mtl) in formats {
            assert_eq!(try_pixel_format(wgpu_fmt), Some(expected_mtl), "{wgpu_fmt:?}");
            assert!(is_mapped_texture_format(wgpu_fmt), "{wgpu_fmt:?}");
            assert!(seen.insert(expected_mtl.0), "duplicate MTLPixelFormat for {wgpu_fmt:?}");
        }
    }
}

//! Fallible mapping from `wgpu::TextureFormat` (including BC1–BC7, ETC2/EAC, and ASTC LDR/sRGB/HDR)
//! to `objc2_metal::MTLPixelFormat`.

use objc2_metal::MTLPixelFormat;

/// Maps `format` to its `MTLPixelFormat`, or `None` when Rune's native Metal backend does not
/// implement `format`.
pub(crate) fn try_pixel_format(format: wgpu::TextureFormat) -> Option<MTLPixelFormat> {
    use MTLPixelFormat as M;
    use wgpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F};
    let mapped = match format {
        F::R8Unorm => M::R8Unorm,
        F::R8Snorm => M::R8Snorm,
        F::R8Uint => M::R8Uint,
        F::R8Sint => M::R8Sint,
        F::R16Unorm => M::R16Unorm,
        F::R16Uint => M::R16Uint,
        F::R16Sint => M::R16Sint,
        F::R16Float => M::R16Float,
        F::Rg8Unorm => M::RG8Unorm,
        F::Rg8Snorm => M::RG8Snorm,
        F::Rg8Uint => M::RG8Uint,
        F::R32Uint => M::R32Uint,
        F::R32Sint => M::R32Sint,
        F::R32Float => M::R32Float,
        F::Rg16Unorm => M::RG16Unorm,
        F::Rg16Uint => M::RG16Uint,
        F::Rg16Float => M::RG16Float,
        F::Rgba8Unorm => M::RGBA8Unorm,
        F::Rgba8UnormSrgb => M::RGBA8Unorm_sRGB,
        F::Rgba8Snorm => M::RGBA8Snorm,
        F::Rgba8Uint => M::RGBA8Uint,
        F::Bgra8Unorm => M::BGRA8Unorm,
        F::Bgra8UnormSrgb => M::BGRA8Unorm_sRGB,
        F::Rgb10a2Unorm => M::RGB10A2Unorm,
        F::Rg11b10Ufloat => M::RG11B10Float,
        F::Rg32Uint => M::RG32Uint,
        F::Rg32Float => M::RG32Float,
        F::Rgba16Unorm => M::RGBA16Unorm,
        F::Rgba16Uint => M::RGBA16Uint,
        F::Rgba16Float => M::RGBA16Float,
        F::Rgba32Uint => M::RGBA32Uint,
        F::Rgba32Float => M::RGBA32Float,
        F::Stencil8 => M::Stencil8,
        F::Depth16Unorm => M::Depth16Unorm,
        F::Depth24Plus => M::Depth32Float,
        F::Depth24PlusStencil8 => M::Depth32Float_Stencil8,
        F::Depth32Float => M::Depth32Float,
        F::Depth32FloatStencil8 => M::Depth32Float_Stencil8,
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
        _ => return None,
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

    use objc2_metal::MTLPixelFormat as M;
    use wgpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F};

    use super::try_pixel_format;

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
            assert!(seen.insert(expected_mtl.0), "duplicate MTLPixelFormat for {wgpu_fmt:?}");
        }
        assert_eq!(try_pixel_format(F::NV12), None);
        assert_eq!(try_pixel_format(F::R64Uint), None);
    }
}

use crate::{Features, TextureDimension, TextureFormat, TextureUsages};

use super::{
    MipmapError, RENDER_DOWNSAMPLE_USAGES, Strategy, select_strategy, supports_metal_blit_format,
    supports_render_downsample_format, validate_metal_blit,
};

const CORE_LINEAR_FORMATS: [TextureFormat; 11] = [
    TextureFormat::R8Unorm,
    TextureFormat::R8Snorm,
    TextureFormat::Rg8Unorm,
    TextureFormat::Rg8Snorm,
    TextureFormat::Rgba8Unorm,
    TextureFormat::Rgba8Snorm,
    TextureFormat::Bgra8Unorm,
    TextureFormat::Rgb10a2Unorm,
    TextureFormat::R16Float,
    TextureFormat::Rg16Float,
    TextureFormat::Rgba16Float,
];

const UNSUPPORTED_BOTH: [TextureFormat; 15] = [
    TextureFormat::Rgb9e5Ufloat,
    TextureFormat::R8Uint,
    TextureFormat::R8Sint,
    TextureFormat::Rgba8Uint,
    TextureFormat::Rgba8Sint,
    TextureFormat::Rgba16Uint,
    TextureFormat::Rgba32Uint,
    TextureFormat::Rgb10a2Uint,
    TextureFormat::Stencil8,
    TextureFormat::Depth16Unorm,
    TextureFormat::Depth24Plus,
    TextureFormat::Depth24PlusStencil8,
    TextureFormat::Depth32Float,
    TextureFormat::Depth32FloatStencil8,
    TextureFormat::Bc7RgbaUnorm,
];

#[test]
fn linear_filterable_color_formats_use_metal_blit_without_extra_features() {
    for fmt in CORE_LINEAR_FORMATS {
        assert!(
            supports_metal_blit_format(fmt, Features::empty()),
            "{fmt:?} must support Metal blit mipgen",
        );
        assert!(
            supports_render_downsample_format(fmt, Features::empty()),
            "{fmt:?} must support render-pass downsample",
        );
    }
}

#[test]
fn srgb_formats_are_excluded_from_metal_blit_and_routed_to_render_pass() {
    for fmt in [TextureFormat::Rgba8UnormSrgb, TextureFormat::Bgra8UnormSrgb] {
        assert!(!supports_metal_blit_format(fmt, Features::all()));
        assert!(supports_render_downsample_format(fmt, Features::empty()));
        assert_eq!(
            validate_metal_blit(fmt, TextureDimension::D2, 1, Features::all()),
            Err(MipmapError::UnsupportedFormat(fmt)),
        );
        // On native Metal with RENDER_ATTACHMENT | TEXTURE_BINDING, sRGB picks RenderPass.
        assert_eq!(
            select_strategy(
                true,
                fmt,
                TextureDimension::D2,
                1,
                4,
                RENDER_DOWNSAMPLE_USAGES,
                Features::empty(),
            ),
            Ok(Some(Strategy::RenderPass)),
        );
        // Without required usages, returns MissingUsage cleanly.
        assert_eq!(
            select_strategy(
                true,
                fmt,
                TextureDimension::D2,
                1,
                4,
                TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
                Features::empty(),
            ),
            Err(MipmapError::MissingUsage {
                required: RENDER_DOWNSAMPLE_USAGES,
                actual: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            }),
        );
        // 3D sRGB cannot use either path.
        assert_eq!(
            select_strategy(
                true,
                fmt,
                TextureDimension::D3,
                1,
                4,
                RENDER_DOWNSAMPLE_USAGES,
                Features::empty(),
            ),
            Err(MipmapError::UnsupportedDimension(TextureDimension::D3)),
        );
    }
}

#[test]
fn float32_and_rg11b10_respect_device_feature_gates() {
    for fmt in [
        TextureFormat::R32Float,
        TextureFormat::Rg32Float,
        TextureFormat::Rgba32Float,
    ] {
        assert!(!supports_metal_blit_format(fmt, Features::empty()));
        assert!(!supports_render_downsample_format(fmt, Features::empty()));
        assert!(supports_metal_blit_format(
            fmt,
            Features::FLOAT32_FILTERABLE,
        ));
        assert!(supports_render_downsample_format(
            fmt,
            Features::FLOAT32_FILTERABLE,
        ));
    }

    assert!(!supports_metal_blit_format(
        TextureFormat::Rg11b10Ufloat,
        Features::empty(),
    ));
    assert!(!supports_render_downsample_format(
        TextureFormat::Rg11b10Ufloat,
        Features::empty(),
    ));
    assert!(supports_metal_blit_format(
        TextureFormat::Rg11b10Ufloat,
        Features::RG11B10UFLOAT_RENDERABLE,
    ));
    assert!(supports_render_downsample_format(
        TextureFormat::Rg11b10Ufloat,
        Features::RG11B10UFLOAT_RENDERABLE,
    ));

    // 16-bit norm: render-pass only when TEXTURE_FORMAT_16BIT_NORM is enabled.
    assert!(!supports_metal_blit_format(
        TextureFormat::Rgba16Unorm,
        Features::all(),
    ));
    assert!(!supports_render_downsample_format(
        TextureFormat::Rgba16Unorm,
        Features::empty(),
    ));
    assert!(supports_render_downsample_format(
        TextureFormat::Rgba16Unorm,
        Features::TEXTURE_FORMAT_16BIT_NORM,
    ));
}

#[test]
fn unsupported_formats_and_dimensions_and_msaa_fail_cleanly() {
    for fmt in UNSUPPORTED_BOTH {
        assert!(
            !supports_metal_blit_format(fmt, Features::all()),
            "{fmt:?} must not support Metal blit",
        );
        assert!(
            !supports_render_downsample_format(fmt, Features::all()),
            "{fmt:?} must not support render-pass downsample",
        );
        assert_eq!(
            select_strategy(
                true,
                fmt,
                TextureDimension::D2,
                1,
                4,
                RENDER_DOWNSAMPLE_USAGES,
                Features::all(),
            ),
            Err(MipmapError::UnsupportedFormat(fmt)),
        );
    }

    // 1D never supported on either backend.
    assert_eq!(
        select_strategy(
            true,
            TextureFormat::Rgba8Unorm,
            TextureDimension::D1,
            1,
            1,
            RENDER_DOWNSAMPLE_USAGES,
            Features::empty(),
        ),
        Err(MipmapError::UnsupportedDimension(TextureDimension::D1)),
    );

    // 3D supported on native Metal blit only, rejected on wgpu render-pass fallback.
    assert_eq!(
        select_strategy(
            true,
            TextureFormat::Rgba16Float,
            TextureDimension::D3,
            1,
            4,
            TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            Features::empty(),
        ),
        Ok(Some(Strategy::MetalBlit)),
    );
    assert_eq!(
        select_strategy(
            false,
            TextureFormat::Rgba16Float,
            TextureDimension::D3,
            1,
            4,
            RENDER_DOWNSAMPLE_USAGES,
            Features::empty(),
        ),
        Err(MipmapError::UnsupportedDimension(TextureDimension::D3)),
    );

    // Multisampled rejected on both paths.
    assert_eq!(
        select_strategy(
            true,
            TextureFormat::Rgba8Unorm,
            TextureDimension::D2,
            4,
            1,
            RENDER_DOWNSAMPLE_USAGES,
            Features::empty(),
        ),
        Err(MipmapError::Multisampled(4)),
    );
}

#[test]
fn single_mip_valid_textures_are_noops_and_metal_blit_skips_usage_requirement() {
    // Valid 1-mip texture is a no-op even without RENDER_ATTACHMENT on both backends.
    assert_eq!(
        select_strategy(
            true,
            TextureFormat::Rgba16Float,
            TextureDimension::D2,
            1,
            1,
            TextureUsages::TEXTURE_BINDING,
            Features::empty(),
        ),
        Ok(None),
    );
    assert_eq!(
        select_strategy(
            false,
            TextureFormat::Rgba16Float,
            TextureDimension::D2,
            1,
            1,
            TextureUsages::TEXTURE_BINDING,
            Features::empty(),
        ),
        Ok(None),
    );
    // Multi-mip linear format on native Metal does not require RENDER_ATTACHMENT.
    assert_eq!(
        select_strategy(
            true,
            TextureFormat::Rgba16Float,
            TextureDimension::D2,
            1,
            5,
            TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            Features::empty(),
        ),
        Ok(Some(Strategy::MetalBlit)),
    );
    // Same texture on wgpu requires TEXTURE_BINDING | RENDER_ATTACHMENT.
    assert_eq!(
        select_strategy(
            false,
            TextureFormat::Rgba16Float,
            TextureDimension::D2,
            1,
            5,
            TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            Features::empty(),
        ),
        Err(MipmapError::MissingUsage {
            required: RENDER_DOWNSAMPLE_USAGES,
            actual: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        }),
    );
}

#[test]
fn compressed_astc_and_etc2_and_planar_formats_are_rejected() {
    let extra = [
        TextureFormat::Etc2Rgb8Unorm,
        TextureFormat::EacRg11Snorm,
        TextureFormat::Astc {
            block: crate::AstcBlock::B4x4,
            channel: crate::AstcChannel::Hdr,
        },
        TextureFormat::NV12,
        TextureFormat::P010,
        TextureFormat::R64Uint,
    ];
    for fmt in extra {
        assert!(!supports_metal_blit_format(fmt, Features::all()));
        assert!(!supports_render_downsample_format(fmt, Features::all()));
    }
}

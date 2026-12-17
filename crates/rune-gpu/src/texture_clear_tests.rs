use crate::types::{Extent3d, ImageSubresourceRange, TextureAspect, TextureDimension, TextureFormat};

use super::{
    ClearAspect, ClearMode, ClearTarget, ClearTextureError, buffer_copy_layout, mip_extent,
    plan_clear_texture,
};

const ZEROS_LEN: usize = 256 << 10;

fn target_2d(
    format: TextureFormat,
    width: u32,
    height: u32,
    layers: u32,
    mips: u32,
    has_render_target: bool,
) -> ClearTarget {
    ClearTarget {
        format,
        dimension: TextureDimension::D2,
        size: Extent3d {
            width,
            height,
            depth_or_array_layers: layers,
        },
        mips,
        sample_count: 1,
        has_render_target,
    }
}

#[test]
fn plans_render_pass_for_2d_cube_and_msaa_render_targets() {
    let cube = target_2d(TextureFormat::Rgba16Float, 64, 64, 6, 7, true);
    let plan = plan_clear_texture(cube, &ImageSubresourceRange::default())
        .expect("valid cube clear")
        .expect("non-empty plan");
    assert_eq!(plan.aspect, ClearAspect::Color);
    assert_eq!(plan.mode, ClearMode::RenderPass);
    assert_eq!(plan.mips, 0..7);
    assert_eq!(plan.layers, 0..6);

    let sub = ImageSubresourceRange {
        aspect: TextureAspect::All,
        base_mip_level: 2,
        mip_level_count: Some(3),
        base_array_layer: 1,
        array_layer_count: Some(4),
    };
    let sub_plan = plan_clear_texture(cube, &sub).unwrap().unwrap();
    assert_eq!(sub_plan.mips, 2..5);
    assert_eq!(sub_plan.layers, 1..5);

    let msaa = ClearTarget {
        sample_count: 4,
        ..target_2d(TextureFormat::Bgra8UnormSrgb, 32, 32, 1, 1, true)
    };
    let msaa_plan = plan_clear_texture(msaa, &ImageSubresourceRange::default())
        .unwrap()
        .unwrap();
    assert_eq!(msaa_plan.mode, ClearMode::RenderPass);
}

#[test]
fn plans_buffer_copy_for_non_renderable_compressed_1d_and_3d() {
    // Non-renderable 2D color lacking RenderTarget usage.
    let copy_only = target_2d(TextureFormat::Rgba8Unorm, 16, 16, 2, 4, false);
    assert_eq!(
        plan_clear_texture(copy_only, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .mode,
        ClearMode::BufferCopy {
            block_bytes: 4,
            block_width: 1,
            block_height: 1,
        }
    );

    // Rgb9e5Ufloat always uses BufferCopy even if has_render_target were true (Mac2 parity).
    let rgb9e5 = target_2d(TextureFormat::Rgb9e5Ufloat, 16, 16, 6, 3, true);
    assert_eq!(
        plan_clear_texture(rgb9e5, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .mode,
        ClearMode::BufferCopy {
            block_bytes: 4,
            block_width: 1,
            block_height: 1,
        }
    );

    // Compressed BC7 and ASTC 5x4.
    let bc7 = target_2d(TextureFormat::Bc7RgbaUnorm, 12, 12, 1, 4, false);
    assert_eq!(
        plan_clear_texture(bc7, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .mode,
        ClearMode::BufferCopy {
            block_bytes: 16,
            block_width: 4,
            block_height: 4,
        }
    );
    let astc = target_2d(
        TextureFormat::Astc {
            block: crate::types::AstcBlock::B5x4,
            channel: crate::types::AstcChannel::Hdr,
        },
        10,
        8,
        1,
        2,
        false,
    );
    assert_eq!(
        plan_clear_texture(astc, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .mode,
        ClearMode::BufferCopy {
            block_bytes: 16,
            block_width: 5,
            block_height: 4,
        }
    );

    // 3D texture uses BufferCopy even with RenderTarget and has logical layer count 1.
    let vol = ClearTarget {
        format: TextureFormat::Rgba16Float,
        dimension: TextureDimension::D3,
        size: Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 8,
        },
        mips: 4,
        sample_count: 1,
        has_render_target: true,
    };
    let vol_plan = plan_clear_texture(vol, &ImageSubresourceRange::default())
        .unwrap()
        .unwrap();
    assert_eq!(vol_plan.layers, 0..1);
    assert_eq!(vol_plan.mips, 0..4);
    assert_eq!(
        vol_plan.mode,
        ClearMode::BufferCopy {
            block_bytes: 8,
            block_width: 1,
            block_height: 1,
        }
    );
    // Requesting layer 1 on a 3D texture with depth 8 must fail layer validation.
    let bad_vol = ImageSubresourceRange {
        base_array_layer: 1,
        array_layer_count: Some(1),
        ..Default::default()
    };
    assert_eq!(
        plan_clear_texture(vol, &bad_vol),
        Err(ClearTextureError::InvalidLayerRange {
            layers: 1,
            base: 1,
            count: Some(1),
        })
    );

    // 1D texture uses BufferCopy.
    let d1 = ClearTarget {
        format: TextureFormat::R8Unorm,
        dimension: TextureDimension::D1,
        size: Extent3d {
            width: 16,
            height: 1,
            depth_or_array_layers: 1,
        },
        mips: 1,
        sample_count: 1,
        has_render_target: false,
    };
    assert_eq!(
        plan_clear_texture(d1, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .mode,
        ClearMode::BufferCopy {
            block_bytes: 1,
            block_width: 1,
            block_height: 1,
        }
    );
}

#[test]
fn validates_color_depth_and_stencil_aspects() {
    let color = target_2d(TextureFormat::Rgba8Unorm, 8, 8, 1, 1, true);
    assert_eq!(
        plan_clear_texture(
            color,
            &ImageSubresourceRange {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::MissingAspect {
            format: TextureFormat::Rgba8Unorm,
            aspect: TextureAspect::DepthOnly,
        })
    );
    assert_eq!(
        plan_clear_texture(
            color,
            &ImageSubresourceRange {
                aspect: TextureAspect::StencilOnly,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::MissingAspect {
            format: TextureFormat::Rgba8Unorm,
            aspect: TextureAspect::StencilOnly,
        })
    );
    assert_eq!(
        plan_clear_texture(
            color,
            &ImageSubresourceRange {
                aspect: TextureAspect::Plane0,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::MissingAspect {
            format: TextureFormat::Rgba8Unorm,
            aspect: TextureAspect::Plane0,
        })
    );

    let depth = target_2d(TextureFormat::Depth32Float, 8, 8, 1, 1, true);
    assert_eq!(
        plan_clear_texture(depth, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .aspect,
        ClearAspect::Depth
    );
    assert_eq!(
        plan_clear_texture(
            depth,
            &ImageSubresourceRange {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            }
        )
        .unwrap()
        .unwrap()
        .aspect,
        ClearAspect::Depth
    );
    assert!(matches!(
        plan_clear_texture(
            depth,
            &ImageSubresourceRange {
                aspect: TextureAspect::StencilOnly,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::MissingAspect { .. })
    ));

    let stencil = target_2d(TextureFormat::Stencil8, 8, 8, 1, 1, true);
    assert_eq!(
        plan_clear_texture(stencil, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .aspect,
        ClearAspect::Stencil
    );
    assert_eq!(
        plan_clear_texture(
            stencil,
            &ImageSubresourceRange {
                aspect: TextureAspect::StencilOnly,
                ..Default::default()
            }
        )
        .unwrap()
        .unwrap()
        .aspect,
        ClearAspect::Stencil
    );
    assert!(matches!(
        plan_clear_texture(
            stencil,
            &ImageSubresourceRange {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::MissingAspect { .. })
    ));

    let combined = target_2d(TextureFormat::Depth32FloatStencil8, 8, 8, 2, 1, true);
    assert_eq!(
        plan_clear_texture(combined, &ImageSubresourceRange::default())
            .unwrap()
            .unwrap()
            .aspect,
        ClearAspect::DepthStencil
    );
    assert_eq!(
        plan_clear_texture(
            combined,
            &ImageSubresourceRange {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            }
        )
        .unwrap()
        .unwrap()
        .aspect,
        ClearAspect::Depth
    );
    assert_eq!(
        plan_clear_texture(
            combined,
            &ImageSubresourceRange {
                aspect: TextureAspect::StencilOnly,
                ..Default::default()
            }
        )
        .unwrap()
        .unwrap()
        .aspect,
        ClearAspect::Stencil
    );
}

#[test]
fn rejects_out_of_range_and_overflowing_mips_and_layers_and_accepts_empty_counts() {
    let t = target_2d(TextureFormat::Rgba8Unorm, 16, 16, 6, 4, true);

    // Explicit zero-count ranges within 0..=total are valid no-ops.
    assert_eq!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_mip_level: 4,
                mip_level_count: Some(0),
                ..Default::default()
            }
        ),
        Ok(None)
    );
    assert_eq!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_array_layer: 6,
                array_layer_count: Some(0),
                ..Default::default()
            }
        ),
        Ok(None)
    );

    // Zero-count past total fails.
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_mip_level: 5,
                mip_level_count: Some(0),
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidMipRange { .. })
    ));

    // base >= total with count None fails.
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_mip_level: 4,
                mip_level_count: None,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidMipRange { .. })
    ));
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_array_layer: 6,
                array_layer_count: None,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidLayerRange { .. })
    ));

    // Overrun and u32 overflow fail cleanly.
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_mip_level: 2,
                mip_level_count: Some(3),
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidMipRange { .. })
    ));
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_mip_level: u32::MAX,
                mip_level_count: Some(1),
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidMipRange { .. })
    ));
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_array_layer: 4,
                array_layer_count: Some(3),
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidLayerRange { .. })
    ));
    assert!(matches!(
        plan_clear_texture(
            t,
            &ImageSubresourceRange {
                base_array_layer: u32::MAX,
                array_layer_count: Some(1),
                ..Default::default()
            }
        ),
        Err(ClearTextureError::InvalidLayerRange { .. })
    ));
}

#[test]
fn rejects_unclearable_textures_without_render_target() {
    let msaa_no_rt = ClearTarget {
        sample_count: 4,
        ..target_2d(TextureFormat::Rgba8Unorm, 16, 16, 1, 1, false)
    };
    assert!(matches!(
        plan_clear_texture(msaa_no_rt, &ImageSubresourceRange::default()),
        Err(ClearTextureError::NoValidClearMode { .. })
    ));

    let depth_no_rt = target_2d(TextureFormat::Depth32Float, 16, 16, 1, 1, false);
    assert!(matches!(
        plan_clear_texture(depth_no_rt, &ImageSubresourceRange::default()),
        Err(ClearTextureError::NoValidClearMode { .. })
    ));

    let nv12 = target_2d(TextureFormat::NV12, 16, 16, 1, 1, false);
    assert!(matches!(
        plan_clear_texture(nv12, &ImageSubresourceRange::default()),
        Err(ClearTextureError::NoValidClearMode { .. })
    ));
    assert!(matches!(
        plan_clear_texture(
            nv12,
            &ImageSubresourceRange {
                aspect: TextureAspect::Plane0,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::NoValidClearMode { .. })
    ));
    assert!(matches!(
        plan_clear_texture(
            nv12,
            &ImageSubresourceRange {
                aspect: TextureAspect::Plane2,
                ..Default::default()
            }
        ),
        Err(ClearTextureError::MissingAspect { .. })
    ));
}

#[test]
fn buffer_copy_layout_aligns_rows_and_respects_zero_buffer_bounds() {
    // 1x1 R8Unorm pads row stride to 4 bytes (Metal buffer_copy_pitch).
    let tiny = buffer_copy_layout(1, 1, 1, 1, ZEROS_LEN).unwrap();
    assert_eq!(tiny.bytes_per_row, 4);
    assert_eq!(tiny.strip_rows, ZEROS_LEN / 4);

    // 3x3 Rg8Unorm -> tight 6 bytes -> aligned to 4 -> 8 bytes (multiple of both 4 and 2).
    let rg8 = buffer_copy_layout(3, 2, 1, 1, ZEROS_LEN).unwrap();
    assert_eq!(rg8.bytes_per_row, 8);
    assert!(rg8.bytes_per_row * rg8.strip_rows <= ZEROS_LEN);

    // Tail compressed mip (6x6 BC7, 4x4x16B blocks) -> 2 blocks wide = 32 bytes, strip is multiple of 4.
    let bc7 = buffer_copy_layout(6, 16, 4, 4, ZEROS_LEN).unwrap();
    assert_eq!(bc7.bytes_per_row, 32);
    assert_eq!(bc7.strip_rows % 4, 0);
    assert!((bc7.strip_rows / 4) * bc7.bytes_per_row <= ZEROS_LEN);

    // Maximum Metal width (16384) of 16-byte texels fits in exactly one 256 KiB strip row.
    let widest = buffer_copy_layout(16384, 16, 1, 1, ZEROS_LEN).unwrap();
    assert_eq!(widest.bytes_per_row, ZEROS_LEN);
    assert_eq!(widest.strip_rows, 1);

    // Wider than the zero buffer returns None instead of reading out of bounds.
    assert_eq!(buffer_copy_layout(16385, 16, 1, 1, ZEROS_LEN), None);
    assert_eq!(buffer_copy_layout(0, 4, 1, 1, ZEROS_LEN), None);
}

#[test]
fn mip_extent_clamps_dimensions_correctly() {
    let ext = Extent3d {
        width: 12,
        height: 6,
        depth_or_array_layers: 8,
    };
    assert_eq!(mip_extent(ext, TextureDimension::D2, 0), (12, 6, 1));
    assert_eq!(mip_extent(ext, TextureDimension::D2, 1), (6, 3, 1));
    assert_eq!(mip_extent(ext, TextureDimension::D2, 2), (3, 1, 1));
    assert_eq!(mip_extent(ext, TextureDimension::D2, 3), (1, 1, 1));
    assert_eq!(mip_extent(ext, TextureDimension::D2, 32), (1, 1, 1));
    assert_eq!(mip_extent(ext, TextureDimension::D3, 1), (6, 3, 4));
    assert_eq!(mip_extent(ext, TextureDimension::D3, 3), (1, 1, 1));
    assert_eq!(mip_extent(ext, TextureDimension::D1, 1), (6, 1, 1));
}

#[test]
fn clear_aspect_helpers_cover_all_format_families() {
    assert_eq!(ClearAspect::for_format_all(TextureFormat::Rgba16Float), ClearAspect::Color);
    assert_eq!(ClearAspect::for_format_all(TextureFormat::Depth32Float), ClearAspect::Depth);
    assert_eq!(ClearAspect::for_format_all(TextureFormat::Stencil8), ClearAspect::Stencil);
    assert_eq!(
        ClearAspect::for_format_all(TextureFormat::Depth32FloatStencil8),
        ClearAspect::DepthStencil
    );
    assert!(ClearAspect::DepthStencil.includes_depth());
    assert!(ClearAspect::DepthStencil.includes_stencil());
    assert!(ClearAspect::Depth.includes_depth());
    assert!(!ClearAspect::Depth.includes_stencil());
    assert!(!ClearAspect::Stencil.includes_depth());
    assert!(ClearAspect::Stencil.includes_stencil());
}

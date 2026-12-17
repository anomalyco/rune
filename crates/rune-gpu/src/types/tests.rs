use super::{
    AstcBlock, AstcChannel, BufferTextureCopyInfoError, DisplayCoarseRange, DisplayHdrInfo,
    DisplayHeadroom, DisplayLuminance, Extent3d, InternalCounter, TexelCopyBufferLayout,
    TextureAspect, TextureDimension, TextureFormat,
};

#[test]
fn physical_size_and_mip_level_size_guard_u32_boundary_and_high_mip_shifts() {
    let astc_12x12 = TextureFormat::Astc {
        block: AstcBlock::B12x12,
        channel: AstcChannel::Unorm,
    };

    let near_max = Extent3d {
        width: u32::MAX,
        height: u32::MAX - 2,
        depth_or_array_layers: 5,
    };
    assert_eq!(
        near_max.physical_size(astc_12x12),
        Extent3d {
            width: u32::MAX,
            height: u32::MAX,
            depth_or_array_layers: 5,
        }
    );

    let max_aligned = Extent3d {
        width: u32::MAX - 3,
        height: 13,
        depth_or_array_layers: 2,
    };
    assert_eq!(
        max_aligned.physical_size(astc_12x12),
        Extent3d {
            width: u32::MAX - 3,
            height: 24,
            depth_or_array_layers: 2,
        }
    );

    let zero = Extent3d {
        width: 0,
        height: 0,
        depth_or_array_layers: 3,
    };
    assert_eq!(
        zero.physical_size(astc_12x12),
        Extent3d {
            width: 0,
            height: 0,
            depth_or_array_layers: 3,
        }
    );

    let base = Extent3d {
        width: 64,
        height: 32,
        depth_or_array_layers: 6,
    };
    for level in [32, 33, 64, u32::MAX] {
        assert_eq!(
            base.mip_level_size(level, TextureDimension::D1),
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            }
        );
        assert_eq!(
            base.mip_level_size(level, TextureDimension::D2),
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 6,
            }
        );
        assert_eq!(
            base.mip_level_size(level, TextureDimension::D3),
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            }
        );
    }

    assert_eq!(
        base.mip_level_size(1, TextureDimension::D2),
        Extent3d {
            width: 32,
            height: 16,
            depth_or_array_layers: 6,
        }
    );
    assert_eq!(
        base.mip_level_size(1, TextureDimension::D3),
        Extent3d {
            width: 32,
            height: 16,
            depth_or_array_layers: 3,
        }
    );
}

#[test]
fn theoretical_memory_footprint_saturates_on_u64_overflow() {
    let huge = Extent3d {
        width: u32::MAX,
        height: u32::MAX,
        depth_or_array_layers: u32::MAX,
    };
    assert_eq!(
        TextureFormat::Rgba32Float.theoretical_memory_footprint(huge),
        u64::MAX
    );

    let astc_12x12 = TextureFormat::Astc {
        block: AstcBlock::B12x12,
        channel: AstcChannel::Unorm,
    };
    assert_eq!(astc_12x12.theoretical_memory_footprint(huge), u64::MAX);

    let approx_overflow = Extent3d {
        width: 1 << 30,
        height: 1 << 30,
        depth_or_array_layers: 1,
    };
    assert_eq!(
        TextureFormat::Rgba32Float.theoretical_memory_footprint(approx_overflow),
        u64::MAX
    );

    let depth_overflow = Extent3d {
        width: u32::MAX,
        height: u32::MAX,
        depth_or_array_layers: 2,
    };
    assert_eq!(
        TextureFormat::R8Unorm.theoretical_memory_footprint(depth_overflow),
        u64::MAX
    );

    let single_max_layer = Extent3d {
        width: u32::MAX,
        height: u32::MAX,
        depth_or_array_layers: 1,
    };
    assert_eq!(
        TextureFormat::R8Unorm.theoretical_memory_footprint(single_max_layer),
        u64::from(u32::MAX) * u64::from(u32::MAX)
    );

    let small = Extent3d {
        width: 4,
        height: 2,
        depth_or_array_layers: 3,
    };
    assert_eq!(
        TextureFormat::Rgba8Unorm.theoretical_memory_footprint(small),
        96
    );
}

#[test]
fn buffer_texture_copy_info_rejects_non_copyable_format_aspects_without_panicking() {
    let layout = TexelCopyBufferLayout::default();
    let size = Extent3d {
        width: 4,
        height: 2,
        depth_or_array_layers: 1,
    };

    for (format, aspect) in [
        (TextureFormat::Depth24Plus, TextureAspect::All),
        (TextureFormat::Depth24Plus, TextureAspect::DepthOnly),
        (TextureFormat::Depth24PlusStencil8, TextureAspect::All),
        (TextureFormat::Depth24PlusStencil8, TextureAspect::DepthOnly),
        (TextureFormat::Depth32FloatStencil8, TextureAspect::All),
        (TextureFormat::NV12, TextureAspect::All),
        (TextureFormat::NV12, TextureAspect::Plane2),
        (TextureFormat::P010, TextureAspect::All),
    ] {
        assert_eq!(
            layout.get_buffer_texture_copy_info(format, aspect, &size),
            Err(BufferTextureCopyInfoError::UnknownFormatCopySize)
        );
    }

    let nv12_plane0 = layout
        .get_buffer_texture_copy_info(TextureFormat::NV12, TextureAspect::Plane0, &size)
        .expect("NV12 plane 0 has a defined copy size");
    assert_eq!(nv12_plane0.block_size_bytes, 1);
    assert_eq!(nv12_plane0.bytes_in_copy, 8);

    let depth32_depth = layout
        .get_buffer_texture_copy_info(
            TextureFormat::Depth32FloatStencil8,
            TextureAspect::DepthOnly,
            &size,
        )
        .expect("Depth32FloatStencil8 depth aspect has a defined copy size");
    assert_eq!(depth32_depth.block_size_bytes, 4);
    assert_eq!(depth32_depth.bytes_in_copy, 32);
}

#[test]
fn tone_map_headroom_rejects_non_positive_and_overflowing_ratios() {
    for bad_current in [0.0, -0.0, -1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let info = DisplayHdrInfo {
            headroom: Some(DisplayHeadroom {
                current: Some(bad_current),
                ..DisplayHeadroom::default()
            }),
            ..DisplayHdrInfo::default()
        };
        assert_eq!(info.tone_map_headroom(), None);
    }

    let fallback_to_luminance = DisplayHdrInfo {
        headroom: Some(DisplayHeadroom {
            current: Some(-2.0),
            ..DisplayHeadroom::default()
        }),
        luminance: Some(DisplayLuminance {
            max_nits: Some(800.0),
            sdr_white_nits: Some(200.0),
            ..DisplayLuminance::default()
        }),
        ..DisplayHdrInfo::default()
    };
    assert_eq!(fallback_to_luminance.tone_map_headroom(), Some(4.0));

    let fallback_to_sdr = DisplayHdrInfo {
        headroom: Some(DisplayHeadroom {
            current: Some(0.0),
            ..DisplayHeadroom::default()
        }),
        coarse: Some(DisplayCoarseRange {
            high_dynamic_range: Some(false),
            ..DisplayCoarseRange::default()
        }),
        ..DisplayHdrInfo::default()
    };
    assert_eq!(fallback_to_sdr.tone_map_headroom(), Some(1.0));

    let positive_current = DisplayHdrInfo {
        headroom: Some(DisplayHeadroom {
            current: Some(2.5),
            ..DisplayHeadroom::default()
        }),
        ..DisplayHdrInfo::default()
    };
    assert_eq!(positive_current.tone_map_headroom(), Some(2.5));

    for (max_nits, sdr_white_nits) in [
        (0.0, 200.0),
        (-100.0, 200.0),
        (1000.0, 0.0),
        (1000.0, -200.0),
        (f32::NAN, 200.0),
        (1000.0, f32::INFINITY),
        (f32::MAX, f32::MIN_POSITIVE),
        (f32::MIN_POSITIVE, f32::MAX),
    ] {
        let info = DisplayHdrInfo {
            luminance: Some(DisplayLuminance {
                max_nits: Some(max_nits),
                sdr_white_nits: Some(sdr_white_nits),
                ..DisplayLuminance::default()
            }),
            ..DisplayHdrInfo::default()
        };
        assert_eq!(info.tone_map_headroom(), None);
    }
}

#[test]
fn internal_counter_sub_handles_isize_min_without_negation_overflow() {
    let counter = InternalCounter::new();
    counter.set(isize::MIN);
    counter.sub(isize::MIN);
    assert_eq!(counter.read(), 0);

    counter.set(-1);
    counter.sub(isize::MIN);
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(counter.read(), isize::MAX);
    #[cfg(not(feature = "test-gpu-counters"))]
    assert_eq!(counter.read(), 0);

    counter.set(0);
    counter.sub(isize::MIN);
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(counter.read(), isize::MIN);
    #[cfg(not(feature = "test-gpu-counters"))]
    assert_eq!(counter.read(), 0);

    counter.set(10);
    counter.sub(3);
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(counter.read(), 7);
    #[cfg(not(feature = "test-gpu-counters"))]
    assert_eq!(counter.read(), 0);
}

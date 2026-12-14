use super::{
    COMPRESSED_TEXTURE_USAGES, METAL_FEATURES, MetalCapabilities, SAMPLE_AND_COPY_USAGES,
    SHADER_F16_MIN_MSL, SampleCounts, clamp_copy_size_to_mip_virtual, is_mapped_texture_format,
    is_supported_texture_format, is_supported_vertex_format, max_color_attachment_bytes_per_sample,
    max_color_attachments, metal_features, pack_block_rows, supports_float32_filterable,
    supports_indirect_first_instance, supports_pipeline_cache,
    supports_rg11b10ufloat_renderable, supports_shader_f16, supports_texture_compression_astc,
    supports_texture_compression_astc_hdr, supports_texture_compression_astc_sliced_3d,
    supports_texture_compression_bc, supports_texture_compression_etc2,
    supports_timestamp_query_inside_encoders, supports_timestamp_query_inside_passes,
    texture_format_features,
    validate_compressed_texture,
};

const ALL_THREE: wgpu::Features = wgpu::Features::FLOAT32_FILTERABLE
    .union(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    .union(wgpu::Features::SHADER_F16);

const ALL_COMPRESSION: wgpu::Features = wgpu::Features::TEXTURE_COMPRESSION_BC
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ETC2)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_HDR)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D);

const BASELINE: wgpu::Features = wgpu::Features::IMMEDIATES
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::DEPTH_CLIP_CONTROL)
    .union(wgpu::Features::PIPELINE_CACHE)
    .union(wgpu::Features::CLEAR_TEXTURE)
    .union(wgpu::Features::EXTERNAL_TEXTURE);

const ALL_SAMPLES: SampleCounts = SampleCounts {
    x2: true,
    x4: true,
    x8: true,
};

const BC_FORMATS: [wgpu::TextureFormat; 14] = [
    wgpu::TextureFormat::Bc1RgbaUnorm,
    wgpu::TextureFormat::Bc1RgbaUnormSrgb,
    wgpu::TextureFormat::Bc2RgbaUnorm,
    wgpu::TextureFormat::Bc2RgbaUnormSrgb,
    wgpu::TextureFormat::Bc3RgbaUnorm,
    wgpu::TextureFormat::Bc3RgbaUnormSrgb,
    wgpu::TextureFormat::Bc4RUnorm,
    wgpu::TextureFormat::Bc4RSnorm,
    wgpu::TextureFormat::Bc5RgUnorm,
    wgpu::TextureFormat::Bc5RgSnorm,
    wgpu::TextureFormat::Bc6hRgbUfloat,
    wgpu::TextureFormat::Bc6hRgbFloat,
    wgpu::TextureFormat::Bc7RgbaUnorm,
    wgpu::TextureFormat::Bc7RgbaUnormSrgb,
];

const ETC2_EAC_FORMATS: [wgpu::TextureFormat; 10] = [
    wgpu::TextureFormat::Etc2Rgb8Unorm,
    wgpu::TextureFormat::Etc2Rgb8UnormSrgb,
    wgpu::TextureFormat::Etc2Rgb8A1Unorm,
    wgpu::TextureFormat::Etc2Rgb8A1UnormSrgb,
    wgpu::TextureFormat::Etc2Rgba8Unorm,
    wgpu::TextureFormat::Etc2Rgba8UnormSrgb,
    wgpu::TextureFormat::EacR11Unorm,
    wgpu::TextureFormat::EacR11Snorm,
    wgpu::TextureFormat::EacRg11Unorm,
    wgpu::TextureFormat::EacRg11Snorm,
];

const ASTC_BLOCKS: [wgpu::AstcBlock; 14] = [
    wgpu::AstcBlock::B4x4,
    wgpu::AstcBlock::B5x4,
    wgpu::AstcBlock::B5x5,
    wgpu::AstcBlock::B6x5,
    wgpu::AstcBlock::B6x6,
    wgpu::AstcBlock::B8x5,
    wgpu::AstcBlock::B8x6,
    wgpu::AstcBlock::B8x8,
    wgpu::AstcBlock::B10x5,
    wgpu::AstcBlock::B10x6,
    wgpu::AstcBlock::B10x8,
    wgpu::AstcBlock::B10x10,
    wgpu::AstcBlock::B12x10,
    wgpu::AstcBlock::B12x12,
];

fn all_compressed_formats() -> Vec<wgpu::TextureFormat> {
    let mut out = Vec::with_capacity(66);
    out.extend_from_slice(&BC_FORMATS);
    out.extend_from_slice(&ETC2_EAC_FORMATS);
    for block in ASTC_BLOCKS {
        for channel in [
            wgpu::AstcChannel::Unorm,
            wgpu::AstcChannel::UnormSrgb,
            wgpu::AstcChannel::Hdr,
        ] {
            out.push(wgpu::TextureFormat::Astc { block, channel });
        }
    }
    out
}

fn desc_2d(
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("test-compressed"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    }
}

#[test]
fn metal_features_constant_includes_baseline_float_f16_and_compression_features() {
    assert!(METAL_FEATURES.contains(BASELINE));
    assert!(METAL_FEATURES.contains(wgpu::Features::EXTERNAL_TEXTURE));
    assert!(METAL_FEATURES.contains(wgpu::Features::TIMESTAMP_QUERY));
    assert!(METAL_FEATURES.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS));
    assert!(METAL_FEATURES.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES));
    assert!(METAL_FEATURES.contains(wgpu::Features::INDIRECT_FIRST_INSTANCE));
    assert!(!METAL_FEATURES.contains(wgpu::Features::MULTI_DRAW_INDIRECT_COUNT));
    assert!(!METAL_FEATURES.contains(wgpu::Features::PIPELINE_STATISTICS_QUERY));
    assert!(METAL_FEATURES.contains(ALL_THREE));
    assert!(METAL_FEATURES.contains(ALL_COMPRESSION));
    assert_eq!(SHADER_F16_MIN_MSL, (2, 3));
}

#[test]
fn apple_silicon_m3_and_m4_macos_offer_all_features_including_compression() {
    let m3_max = MetalCapabilities {
        timestamp_query: true,
        timestamp_at_blit_boundary: false,
        timestamp_at_draw_boundary: false,
        timestamp_at_dispatch_boundary: false,
        statistic_counter_set: false,
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: true,
        apple9: true,
        mac2: true,
        metal3: true,
        float32_filtering: Some(true),
        bc_texture_compression: Some(true),
        binary_archive: Some(true),
        argument_buffers_tier2: true,
        supports_raytracing: true,
        msl_version: (4, 0),
    };
    let offered = metal_features(m3_max);
    let apple_silicon_expected = METAL_FEATURES - wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES;
    assert_eq!(offered, apple_silicon_expected);
    assert!(supports_timestamp_query_inside_encoders(m3_max));
    assert!(!supports_timestamp_query_inside_passes(m3_max));
    assert!(supports_indirect_first_instance(m3_max));
    assert!(supports_pipeline_cache(m3_max));
    assert!(supports_float32_filterable(m3_max));
    assert!(supports_rg11b10ufloat_renderable(m3_max));
    assert!(supports_shader_f16(m3_max));
    assert!(supports_texture_compression_bc(m3_max));
    assert!(supports_texture_compression_etc2(m3_max));
    assert!(supports_texture_compression_astc(m3_max));
    assert!(supports_texture_compression_astc_hdr(m3_max));
    assert!(supports_texture_compression_astc_sliced_3d(m3_max));
}

#[test]
fn apple_silicon_m1_and_m2_macos_and_capture_proxy_offer_all_features() {
    let m1 = MetalCapabilities {
        timestamp_query: true,
        timestamp_at_blit_boundary: false,
        timestamp_at_draw_boundary: false,
        timestamp_at_dispatch_boundary: false,
        statistic_counter_set: false,
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: true,
        apple9: false,
        mac2: true,
        metal3: true,
        float32_filtering: Some(true),
        bc_texture_compression: Some(true),
        binary_archive: Some(true),
        argument_buffers_tier2: true,
        supports_raytracing: true,
        msl_version: (3, 2),
    };
    let expected = METAL_FEATURES - wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES;
    assert_eq!(metal_features(m1), expected);

    // Under CaptureMTLDevice the proxy may not declare `supports32BitFloatFiltering`,
    // `supportsBCTextureCompression`, or `architecture`; `Mac2` guarantees float/BC and
    // absent `architecture` falls back to `PIPELINE_CACHE` enabled.
    let capture_proxy = MetalCapabilities {
        float32_filtering: None,
        bc_texture_compression: None,
        binary_archive: None,
        ..m1
    };
    assert_eq!(metal_features(capture_proxy), expected);
}

#[test]
fn ios_apple_gpu_families_gate_float32_rg11b10_and_compression_accurately() {
    use wgpu::Features as F;

    // A17 Pro / A18 (Apple9) without Mac2 or BC: offers ETC2, ASTC, ASTC HDR, ASTC 3D, not BC.
    let a17 = MetalCapabilities {
        timestamp_query: true,
        timestamp_at_blit_boundary: false,
        timestamp_at_draw_boundary: false,
        timestamp_at_dispatch_boundary: false,
        statistic_counter_set: false,
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: true,
        apple9: true,
        mac2: false,
        metal3: true,
        float32_filtering: None,
        bc_texture_compression: Some(false),
        binary_archive: Some(true),
        argument_buffers_tier2: true,
        supports_raytracing: true,
        msl_version: (3, 2),
    };
    let a17_features = metal_features(a17);
    assert!(a17_features.contains(ALL_THREE));
    assert!(!a17_features.intersects(F::TEXTURE_COMPRESSION_BC | F::TEXTURE_COMPRESSION_BC_SLICED_3D));
    assert!(a17_features.contains(
        F::TEXTURE_COMPRESSION_ETC2
            | F::TEXTURE_COMPRESSION_ASTC
            | F::TEXTURE_COMPRESSION_ASTC_HDR
            | F::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
    ));

    // A14-A16 (Apple7/Apple8) on iOS: lacks 32-bit float filtering & BC, has ETC2 + ASTC HDR/3D.
    let a15 = MetalCapabilities {
        timestamp_query: true,
        timestamp_at_blit_boundary: false,
        timestamp_at_draw_boundary: false,
        timestamp_at_dispatch_boundary: false,
        statistic_counter_set: false,
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: true,
        apple9: false,
        mac2: false,
        metal3: true,
        float32_filtering: Some(false),
        bc_texture_compression: Some(false),
        binary_archive: Some(true),
        argument_buffers_tier2: true,
        supports_raytracing: true,
        msl_version: (3, 1),
    };
    let a15_features = metal_features(a15);
    assert!(!a15_features.contains(F::FLOAT32_FILTERABLE));
    assert!(a15_features.contains(F::RG11B10UFLOAT_RENDERABLE));
    assert!(a15_features.contains(F::SHADER_F16));
    assert!(a15_features.contains(F::TEXTURE_COMPRESSION_ASTC_HDR));
    assert!(!a15_features.contains(F::TEXTURE_COMPRESSION_BC));

    // A12 (Apple5): supports ETC2, ASTC LDR, and ASTC 3D, but lacks ASTC HDR (Apple6+).
    let a12 = MetalCapabilities {
        apple6: false,
        metal3: false,
        argument_buffers_tier2: false,
        ..a15
    };
    let a12_features = metal_features(a12);
    assert!(a12_features.contains(
        F::TEXTURE_COMPRESSION_ETC2
            | F::TEXTURE_COMPRESSION_ASTC
            | F::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
    ));
    assert!(!a12_features.contains(F::TEXTURE_COMPRESSION_ASTC_HDR));

    // A8 (Apple2): supports ETC2 and ASTC LDR, lacks ASTC 3D (Apple3+), ASTC HDR, BC, RG11, f32 filter.
    let a8 = MetalCapabilities {
        timestamp_query: false,
        timestamp_at_blit_boundary: false,
        timestamp_at_draw_boundary: false,
        timestamp_at_dispatch_boundary: false,
        statistic_counter_set: false,
        apple1: true,
        apple2: true,
        apple3: false,
        apple6: false,
        apple9: false,
        mac2: false,
        metal3: false,
        float32_filtering: Some(false),
        bc_texture_compression: Some(false),
        binary_archive: None,
        argument_buffers_tier2: false,
        supports_raytracing: false,
        msl_version: (2, 3),
    };
    let a8_features = metal_features(a8);
    assert!(!a8_features.contains(F::TIMESTAMP_QUERY));
    assert!(!a8_features.contains(F::FLOAT32_FILTERABLE));
    assert!(!a8_features.contains(F::INDIRECT_FIRST_INSTANCE));
    assert!(!a8_features.contains(F::RG11B10UFLOAT_RENDERABLE));
    assert!(a8_features.contains(F::SHADER_F16));
    assert!(a8_features.contains(F::TEXTURE_COMPRESSION_ETC2 | F::TEXTURE_COMPRESSION_ASTC));
    assert!(!a8_features.intersects(
        F::TEXTURE_COMPRESSION_BC
            | F::TEXTURE_COMPRESSION_BC_SLICED_3D
            | F::TEXTURE_COMPRESSION_ASTC_HDR
            | F::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
    ));
    assert!(a8_features.contains(BASELINE));

    // A7 (Apple1 only): lacks Apple2+, so offers no compressed formats.
    let a7 = MetalCapabilities { apple2: false, ..a8 };
    assert!(!metal_features(a7).intersects(ALL_COMPRESSION));
}

#[test]
fn intel_amd_and_legacy_mac_gpus_never_falsely_advertise_unsupported_features() {
    use wgpu::Features as F;

    // Modern Intel/AMD Mac2 GPU: supports BC (and BC 3D), never ETC2 or ASTC.
    let intel_mac2 = MetalCapabilities {
        timestamp_query: true,
        timestamp_at_blit_boundary: true,
        timestamp_at_draw_boundary: true,
        timestamp_at_dispatch_boundary: true,
        statistic_counter_set: true,
        apple1: false,
        apple2: false,
        apple3: false,
        apple6: false,
        apple9: false,
        mac2: true,
        metal3: false,
        float32_filtering: Some(true),
        bc_texture_compression: Some(true),
        binary_archive: Some(true),
        argument_buffers_tier2: true,
        supports_raytracing: false,
        msl_version: (3, 1),
    };
    let intel_features = metal_features(intel_mac2);
    assert!(intel_features.contains(ALL_THREE | F::INDIRECT_FIRST_INSTANCE));
    assert!(!intel_features.contains(F::MULTI_DRAW_INDIRECT_COUNT));
    assert!(intel_features.contains(F::TEXTURE_COMPRESSION_BC | F::TEXTURE_COMPRESSION_BC_SLICED_3D));
    assert!(!intel_features.intersects(
        F::TEXTURE_COMPRESSION_ETC2
            | F::TEXTURE_COMPRESSION_ASTC
            | F::TEXTURE_COMPRESSION_ASTC_HDR
            | F::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
    ));

    // Explicit runtime `false` from `supports32BitFloatFiltering` / `supportsBCTextureCompression`
    // overrides the `Mac2` fallback.
    let no_f32_or_bc = MetalCapabilities {
        float32_filtering: Some(false),
        bc_texture_compression: Some(false),
        ..intel_mac2
    };
    let restricted = metal_features(no_f32_or_bc);
    assert!(!restricted.contains(F::FLOAT32_FILTERABLE));
    assert!(!restricted.intersects(F::TEXTURE_COMPRESSION_BC | F::TEXTURE_COMPRESSION_BC_SLICED_3D));
    assert!(restricted.contains(F::RG11B10UFLOAT_RENDERABLE | F::SHADER_F16));

    // Legacy pre-Mac2 (e.g. OCLP Intel HD 4000 / unknown GPU): offers only baseline.
    let legacy = MetalCapabilities {
        msl_version: (2, 3),
        ..MetalCapabilities::default()
    };
    let legacy_features = metal_features(legacy);
    assert!(!legacy_features.intersects(ALL_THREE | ALL_COMPRESSION));
    assert_eq!(legacy_features, BASELINE);
}

#[test]
fn paravirtual_gpu_and_low_msl_version_gating() {
    use wgpu::Features as F;

    let pv_no_filter = MetalCapabilities {
        timestamp_query: false,
        timestamp_at_blit_boundary: false,
        timestamp_at_draw_boundary: false,
        timestamp_at_dispatch_boundary: false,
        statistic_counter_set: false,
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: false,
        apple9: false,
        mac2: false,
        metal3: false,
        float32_filtering: Some(false),
        bc_texture_compression: Some(false),
        binary_archive: Some(false),
        argument_buffers_tier2: false,
        supports_raytracing: false,
        msl_version: (3, 1),
    };
    let pv_features = metal_features(pv_no_filter);
    assert!(!pv_features.contains(F::PIPELINE_CACHE));
    assert!(!pv_features.contains(F::FLOAT32_FILTERABLE));
    assert!(!pv_features.contains(F::TEXTURE_COMPRESSION_BC));
    assert!(!pv_features.contains(F::TEXTURE_COMPRESSION_ASTC_HDR));
    assert!(pv_features.contains(
        F::RG11B10UFLOAT_RENDERABLE
            | F::SHADER_F16
            | F::TEXTURE_COMPRESSION_ETC2
            | F::TEXTURE_COMPRESSION_ASTC
            | F::TEXTURE_COMPRESSION_ASTC_SLICED_3D,
    ));

    let pv_with_filter_and_bc = MetalCapabilities {
        float32_filtering: Some(true),
        bc_texture_compression: Some(true),
        ..pv_no_filter
    };
    assert!(metal_features(pv_with_filter_and_bc).contains(ALL_THREE | F::TEXTURE_COMPRESSION_BC));

    // MSL below 2.3 disables SHADER_F16 even on Apple1/Mac2.
    let old_msl = MetalCapabilities {
        apple1: true,
        apple3: true,
        mac2: true,
        float32_filtering: Some(true),
        bc_texture_compression: Some(true),
        msl_version: (2, 2),
        ..MetalCapabilities::default()
    };
    assert!(!metal_features(old_msl).contains(F::SHADER_F16));
    assert!(metal_features(old_msl).contains(F::FLOAT32_FILTERABLE | F::RG11B10UFLOAT_RENDERABLE));
}

#[test]
fn compressed_texture_format_features_are_strictly_sample_filter_copy_only() {
    use wgpu::{Features as F, TextureFormatFeatureFlags as FF, TextureUsages as U};

    let forbidden_usages =
        U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT | U::STORAGE_BINDING | U::STORAGE_ATOMIC;
    let forbidden_flags = FF::BLENDABLE
        | FF::MULTISAMPLE_RESOLVE
        | FF::MULTISAMPLE_X2
        | FF::MULTISAMPLE_X4
        | FF::MULTISAMPLE_X8
        | FF::MULTISAMPLE_X16
        | FF::STORAGE_READ_ONLY
        | FF::STORAGE_WRITE_ONLY
        | FF::STORAGE_READ_WRITE
        | FF::STORAGE_ATOMIC;

    let all = all_compressed_formats();
    assert_eq!(all.len(), 66);

    for fmt in all {
        assert!(fmt.is_compressed(), "{fmt:?} must be compressed");
        let req = fmt.required_features();
        assert!(!req.is_empty(), "{fmt:?} must declare a required feature");

        // Enabled when adapter advertises its required feature.
        let on = texture_format_features(fmt, METAL_FEATURES, ALL_SAMPLES);
        assert_eq!(on.allowed_usages, COMPRESSED_TEXTURE_USAGES, "{fmt:?} usages");
        assert!(!on.allowed_usages.intersects(forbidden_usages), "{fmt:?} forbidden usages");
        assert_eq!(on.flags, FF::FILTERABLE, "{fmt:?} flags");
        assert!(!on.flags.intersects(forbidden_flags), "{fmt:?} forbidden flags");

        // Empty when adapter lacks its specific required feature (even if all other compression
        // features are enabled).
        let off = texture_format_features(fmt, METAL_FEATURES - req, ALL_SAMPLES);
        assert_eq!(off.allowed_usages, U::empty(), "{fmt:?} must have no usages without {req:?}");
        assert_eq!(off.flags, FF::empty(), "{fmt:?} must have no flags without {req:?}");
    }

    // Cross-isolation: ASTC LDR does not unlock ASTC HDR, and vice versa.
    let astc_ldr = wgpu::TextureFormat::Astc {
        block: wgpu::AstcBlock::B4x4,
        channel: wgpu::AstcChannel::UnormSrgb,
    };
    let astc_hdr = wgpu::TextureFormat::Astc {
        block: wgpu::AstcBlock::B4x4,
        channel: wgpu::AstcChannel::Hdr,
    };
    assert_eq!(
        texture_format_features(astc_hdr, F::TEXTURE_COMPRESSION_ASTC, ALL_SAMPLES).allowed_usages,
        U::empty(),
    );
    assert_eq!(
        texture_format_features(astc_ldr, F::TEXTURE_COMPRESSION_ASTC_HDR, ALL_SAMPLES)
            .allowed_usages,
        U::empty(),
    );
}

#[test]
fn texture_format_features_gate_float32_filtering_and_rg11b10_renderability() {
    use wgpu::{TextureFormat as Tf, TextureFormatFeatureFlags as F, TextureUsages as U};

    for fmt in [Tf::R32Float, Tf::Rg32Float, Tf::Rgba32Float] {
        let with = texture_format_features(fmt, METAL_FEATURES, ALL_SAMPLES);
        assert!(with.flags.contains(F::FILTERABLE), "{fmt:?} filterable with feature");

        let without = texture_format_features(
            fmt,
            METAL_FEATURES - wgpu::Features::FLOAT32_FILTERABLE,
            ALL_SAMPLES,
        );
        assert!(!without.flags.contains(F::FILTERABLE), "{fmt:?} unfilterable without feature");
    }

    // 16-bit float remains filterable even without FLOAT32_FILTERABLE.
    let f16_tex = texture_format_features(
        Tf::Rgba16Float,
        METAL_FEATURES - wgpu::Features::FLOAT32_FILTERABLE,
        ALL_SAMPLES,
    );
    assert!(f16_tex.flags.contains(F::FILTERABLE));

    // Rg11b10Ufloat always filters, and gains render/blend/MSAA/storage only with the feature.
    let rg11_on = texture_format_features(Tf::Rg11b10Ufloat, METAL_FEATURES, ALL_SAMPLES);
    assert!(rg11_on.allowed_usages.contains(U::RENDER_ATTACHMENT | U::STORAGE_BINDING | U::TEXTURE_BINDING));
    assert!(rg11_on.flags.contains(F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE | F::MULTISAMPLE_X4));

    let rg11_off = texture_format_features(
        Tf::Rg11b10Ufloat,
        METAL_FEATURES - wgpu::Features::RG11B10UFLOAT_RENDERABLE,
        ALL_SAMPLES,
    );
    assert!(rg11_off.allowed_usages.contains(U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST));
    assert!(!rg11_off.allowed_usages.intersects(U::RENDER_ATTACHMENT | U::STORAGE_BINDING));
    assert!(rg11_off.flags.contains(F::FILTERABLE));
    assert!(!rg11_off.flags.intersects(
        F::BLENDABLE | F::MULTISAMPLE_RESOLVE | F::MULTISAMPLE_X2 | F::MULTISAMPLE_X4 | F::MULTISAMPLE_X8
    ));

    // Integer formats stay non-filterable and keep their MSAA sample counts.
    let uint_tex = texture_format_features(Tf::Rgba8Uint, METAL_FEATURES, SampleCounts { x2: false, x4: true, x8: false });
    assert!(!uint_tex.flags.intersects(F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE));
    assert!(uint_tex.flags.contains(F::MULTISAMPLE_X4));
    assert!(!uint_tex.flags.intersects(F::MULTISAMPLE_X2 | F::MULTISAMPLE_X8));
}

#[test]
fn validate_compressed_texture_accepts_valid_and_rejects_invalid_descriptors() {
    use wgpu::{AstcBlock as B, AstcChannel as C, Features as F, TextureDimension as D, TextureFormat as Tf, TextureUsages as U};

    let sample_copy = U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC;

    // Valid 2D BC7 with full mip chain and sRGB view aliasing.
    let mut valid_bc7 = desc_2d(Tf::Bc7RgbaUnorm, 12, 12, sample_copy);
    valid_bc7.mip_level_count = 4;
    valid_bc7.view_formats = &[Tf::Bc7RgbaUnormSrgb];
    assert!(validate_compressed_texture(&valid_bc7, F::TEXTURE_COMPRESSION_BC).is_ok());

    // Valid non-square ASTC 5x4.
    let astc_5x4 = Tf::Astc { block: B::B5x4, channel: C::Unorm };
    assert!(validate_compressed_texture(&desc_2d(astc_5x4, 10, 8, sample_copy), F::TEXTURE_COMPRESSION_ASTC).is_ok());

    // Missing feature.
    assert!(validate_compressed_texture(&valid_bc7, F::empty()).is_err());
    let astc_hdr = Tf::Astc { block: B::B4x4, channel: C::Hdr };
    assert!(validate_compressed_texture(&desc_2d(astc_hdr, 4, 4, sample_copy), F::TEXTURE_COMPRESSION_ASTC).is_err());
    assert!(validate_compressed_texture(&desc_2d(astc_hdr, 4, 4, sample_copy), F::TEXTURE_COMPRESSION_ASTC_HDR).is_ok());

    // Disallowed usages.
    for bad in [U::RENDER_ATTACHMENT, U::STORAGE_BINDING, U::TRANSIENT_ATTACHMENT, U::STORAGE_ATOMIC] {
        let d = desc_2d(Tf::Bc7RgbaUnormSrgb, 8, 8, U::TEXTURE_BINDING | bad);
        assert!(validate_compressed_texture(&d, METAL_FEATURES).is_err(), "{bad:?} must fail");
    }
    assert!(validate_compressed_texture(&desc_2d(Tf::Bc1RgbaUnorm, 4, 4, U::empty()), METAL_FEATURES).is_err());

    // Multisampling rejected.
    let mut msaa = desc_2d(Tf::Bc7RgbaUnorm, 8, 8, sample_copy);
    msaa.sample_count = 4;
    assert!(validate_compressed_texture(&msaa, METAL_FEATURES).is_err());

    // Dimensions: D1 rejected; D3 requires SLICED_3D for BC/ASTC and is never valid for ETC2.
    let mut d1 = desc_2d(Tf::Bc1RgbaUnorm, 4, 1, sample_copy);
    d1.dimension = D::D1;
    assert!(validate_compressed_texture(&d1, METAL_FEATURES).is_err());

    let mut d3_bc = desc_2d(Tf::Bc7RgbaUnorm, 8, 8, sample_copy);
    d3_bc.dimension = D::D3;
    d3_bc.size.depth_or_array_layers = 2;
    assert!(validate_compressed_texture(&d3_bc, F::TEXTURE_COMPRESSION_BC).is_err());
    assert!(validate_compressed_texture(&d3_bc, F::TEXTURE_COMPRESSION_BC | F::TEXTURE_COMPRESSION_BC_SLICED_3D).is_ok());

    let mut d3_astc = desc_2d(astc_5x4, 10, 8, sample_copy);
    d3_astc.dimension = D::D3;
    d3_astc.size.depth_or_array_layers = 2;
    assert!(validate_compressed_texture(&d3_astc, F::TEXTURE_COMPRESSION_ASTC).is_err());
    assert!(validate_compressed_texture(&d3_astc, F::TEXTURE_COMPRESSION_ASTC | F::TEXTURE_COMPRESSION_ASTC_SLICED_3D).is_ok());

    let mut d3_etc = desc_2d(Tf::Etc2Rgb8Unorm, 8, 8, sample_copy);
    d3_etc.dimension = D::D3;
    assert!(validate_compressed_texture(&d3_etc, METAL_FEATURES).is_err());

    // Zero or misaligned mip-0 dimensions rejected.
    assert!(validate_compressed_texture(&desc_2d(Tf::Bc7RgbaUnorm, 0, 4, sample_copy), METAL_FEATURES).is_err());
    assert!(validate_compressed_texture(&desc_2d(Tf::Bc7RgbaUnorm, 6, 8, sample_copy), METAL_FEATURES).is_err());
    assert!(validate_compressed_texture(&desc_2d(astc_5x4, 8, 8, sample_copy), METAL_FEATURES).is_err());
    assert!(validate_compressed_texture(&desc_2d(astc_5x4, 10, 6, sample_copy), METAL_FEATURES).is_err());

    // Invalid mip counts rejected.
    let mut bad_mips = desc_2d(Tf::Bc7RgbaUnorm, 8, 8, sample_copy);
    bad_mips.mip_level_count = 0;
    assert!(validate_compressed_texture(&bad_mips, METAL_FEATURES).is_err());
    bad_mips.mip_level_count = 5; // max for 8x8 is 4
    assert!(validate_compressed_texture(&bad_mips, METAL_FEATURES).is_err());

    // Incompatible view format rejected.
    let mut bad_view = desc_2d(Tf::Bc7RgbaUnorm, 8, 8, sample_copy);
    bad_view.view_formats = &[Tf::Bc1RgbaUnorm];
    assert!(validate_compressed_texture(&bad_view, METAL_FEATURES).is_err());

    // Uncompressed textures are unaffected.
    assert!(validate_compressed_texture(&desc_2d(Tf::Rgba8Unorm, 5, 3, U::RENDER_ATTACHMENT), F::empty()).is_ok());
}

#[test]
fn clamp_copy_size_to_mip_virtual_handles_small_and_npot_compressed_mips() {
    let ext = |w, h| wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    let at = |x, y| wgpu::Origin3d { x, y, z: 0 };

    // 8x8 BC7: mip 0 = 8x8, mip 1 = 4x4, mip 2 = 2x2 (physical 4x4), mip 3 = 1x1 (physical 4x4).
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(8, 8), 0, at(0, 0), ext(8, 8)), (8, 8));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(8, 8), 1, at(0, 0), ext(4, 4)), (4, 4));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(8, 8), 2, at(0, 0), ext(4, 4)), (2, 2));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(8, 8), 3, at(0, 0), ext(4, 4)), (1, 1));

    // 12x12 BC7: mip 1 = 6x6 (physical 8x8); full copy and right-edge sub-block at x=4.
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(12, 12), 1, at(0, 0), ext(8, 8)), (6, 6));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(12, 12), 1, at(4, 0), ext(4, 4)), (2, 4));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(12, 12), 1, at(4, 4), ext(4, 4)), (2, 2));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(12, 12), 2, at(0, 0), ext(4, 4)), (3, 3));

    // 10x8 ASTC 5x4: mip 1 = 5x4, mip 2 = 2x2 (physical 5x4), mip 3 = 1x1 (physical 5x4).
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(10, 8), 1, at(0, 0), ext(5, 4)), (5, 4));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(10, 8), 2, at(0, 0), ext(5, 4)), (2, 2));
    assert_eq!(clamp_copy_size_to_mip_virtual(ext(10, 8), 3, at(0, 0), ext(5, 4)), (1, 1));
}

#[test]
fn pack_block_rows_repacks_only_unaligned_multi_row_or_multi_slice_compressed_writes() {
    let bc7 = wgpu::TextureFormat::Bc7RgbaUnorm; // 4x4, 16 bytes/block
    let size_2rows = wgpu::Extent3d { width: 4, height: 8, depth_or_array_layers: 1 };

    // Aligned stride (16 or 256) returns None (zero-copy fast path).
    assert!(pack_block_rows(&[0u8; 32], bc7, size_2rows, 16, 32).is_none());
    assert!(pack_block_rows(&[0u8; 272], bc7, size_2rows, 256, 512).is_none());

    // Single row, single slice returns None even with unaligned stride.
    let size_1x1 = wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    assert!(pack_block_rows(&[0u8; 16], bc7, size_1x1, 20, 20).is_none());

    // Uncompressed format returns None.
    assert!(pack_block_rows(&[0u8; 64], wgpu::TextureFormat::Rgba8Unorm, size_2rows, 18, 144).is_none());

    // Unaligned stride (20 bytes) across 2 block rows, 2 layers with rows_per_image = 3 (60 bytes/slice).
    // Span ends right after the last valid row of slice 1: 60 + 20 + 16 = 96 bytes.
    let mut src = vec![0xAAu8; 96];
    let fill = |buf: &mut [u8], at: usize, tag: u8| {
        for (i, b) in buf[at..at + 16].iter_mut().enumerate() {
            *b = tag + i as u8;
        }
    };
    fill(&mut src, 0, 0x10);
    fill(&mut src, 20, 0x20);
    fill(&mut src, 60, 0x30);
    fill(&mut src, 80, 0x40);

    let size_2layers = wgpu::Extent3d { width: 4, height: 8, depth_or_array_layers: 2 };
    let (packed, row_bytes, image_bytes) =
        pack_block_rows(&src, bc7, size_2layers, 20, 60).expect("must repack unaligned stride");
    assert_eq!(row_bytes, 16);
    assert_eq!(image_bytes, 32);
    assert_eq!(packed.len(), 64);
    assert_eq!(&packed[0..16], &src[0..16]);
    assert_eq!(&packed[16..32], &src[20..36]);
    assert_eq!(&packed[32..48], &src[60..76]);
    assert_eq!(&packed[48..64], &src[80..96]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn naga_validates_enable_f16_wgsl_only_with_shader_float16_capability() {
    use wgpu::naga::{
        self,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let wgsl = r#"
enable f16;
@group(0) @binding(0) var<storage, read> src: array<vec4<f16>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f16>>;
@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    dst[id.x] = fma(src[id.x], vec4<f16>(1.5h), vec4<f16>(0.25h));
}
"#;
    let module = naga::front::wgsl::parse_str(wgsl).expect("parse f16 WGSL");
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .expect("validate f16 WGSL with SHADER_FLOAT16");
    let without_f16 = Validator::new(
        ValidationFlags::all(),
        Capabilities::all() - Capabilities::SHADER_FLOAT16,
    )
    .validate(&module);
    assert!(without_f16.is_err(), "f16 WGSL must fail validation without SHADER_FLOAT16");
}

const CORE_TEXTURE_FORMATS: [wgpu::TextureFormat; 42] = [
    wgpu::TextureFormat::R8Unorm,
    wgpu::TextureFormat::R8Snorm,
    wgpu::TextureFormat::R8Uint,
    wgpu::TextureFormat::R8Sint,
    wgpu::TextureFormat::R16Uint,
    wgpu::TextureFormat::R16Sint,
    wgpu::TextureFormat::R16Float,
    wgpu::TextureFormat::Rg8Unorm,
    wgpu::TextureFormat::Rg8Snorm,
    wgpu::TextureFormat::Rg8Uint,
    wgpu::TextureFormat::Rg8Sint,
    wgpu::TextureFormat::R32Uint,
    wgpu::TextureFormat::R32Sint,
    wgpu::TextureFormat::R32Float,
    wgpu::TextureFormat::Rg16Uint,
    wgpu::TextureFormat::Rg16Sint,
    wgpu::TextureFormat::Rg16Float,
    wgpu::TextureFormat::Rgba8Unorm,
    wgpu::TextureFormat::Rgba8UnormSrgb,
    wgpu::TextureFormat::Rgba8Snorm,
    wgpu::TextureFormat::Rgba8Uint,
    wgpu::TextureFormat::Rgba8Sint,
    wgpu::TextureFormat::Bgra8Unorm,
    wgpu::TextureFormat::Bgra8UnormSrgb,
    wgpu::TextureFormat::Rgb9e5Ufloat,
    wgpu::TextureFormat::Rgb10a2Uint,
    wgpu::TextureFormat::Rgb10a2Unorm,
    wgpu::TextureFormat::Rg11b10Ufloat,
    wgpu::TextureFormat::Rg32Uint,
    wgpu::TextureFormat::Rg32Sint,
    wgpu::TextureFormat::Rg32Float,
    wgpu::TextureFormat::Rgba16Uint,
    wgpu::TextureFormat::Rgba16Sint,
    wgpu::TextureFormat::Rgba16Float,
    wgpu::TextureFormat::Rgba32Uint,
    wgpu::TextureFormat::Rgba32Sint,
    wgpu::TextureFormat::Rgba32Float,
    wgpu::TextureFormat::Stencil8,
    wgpu::TextureFormat::Depth16Unorm,
    wgpu::TextureFormat::Depth24Plus,
    wgpu::TextureFormat::Depth24PlusStencil8,
    wgpu::TextureFormat::Depth32Float,
];

#[test]
fn all_42_core_texture_formats_are_mapped_and_expose_accurate_features() {
    use wgpu::{Features as F, TextureFormat as Tf, TextureFormatFeatureFlags as FF, TextureUsages as U};

    let msaa4 = SampleCounts { x2: true, x4: true, x8: false };
    for fmt in CORE_TEXTURE_FORMATS {
        assert!(fmt.required_features().is_empty(), "{fmt:?} must need no wgpu feature");
        assert!(is_mapped_texture_format(fmt), "{fmt:?} must be mapped");
        assert!(is_supported_texture_format(fmt, F::empty()), "{fmt:?} must be supported with empty features");

        let ff = texture_format_features(fmt, F::empty(), msaa4);
        assert!(ff.allowed_usages.contains(SAMPLE_AND_COPY_USAGES), "{fmt:?} must allow sample/copy");
        assert!(!ff.allowed_usages.contains(U::STORAGE_ATOMIC), "{fmt:?} must not advertise STORAGE_ATOMIC");
        assert!(!ff.flags.contains(FF::STORAGE_ATOMIC), "{fmt:?} must not advertise STORAGE_ATOMIC flag");

        let guaranteed = fmt.guaranteed_format_features(F::empty());
        assert!(
            ff.allowed_usages.contains(guaranteed.allowed_usages),
            "{fmt:?}: allowed_usages {:?} missing guaranteed {:?}",
            ff.allowed_usages,
            guaranteed.allowed_usages,
        );
        // Check guaranteed flags (wgpu-types sets BLENDABLE on non-renderable Rgb9e5Ufloat and
        // MULTISAMPLE_X4/BLENDABLE on non-renderable Rg11b10Ufloat without the renderable feature).
        let mut expected_flags = guaranteed.flags;
        if matches!(fmt, Tf::Rgb9e5Ufloat | Tf::Rg11b10Ufloat) {
            expected_flags.remove(FF::BLENDABLE | FF::MULTISAMPLE_X4);
        }
        assert!(
            ff.flags.contains(expected_flags),
            "{fmt:?}: flags {:?} missing guaranteed {:?}",
            ff.flags,
            expected_flags,
        );
    }

    // Rgb9e5Ufloat is strictly sample/filter/copy-only across all Metal tiers (safe on Intel Mac2).
    let rgb9e5 = texture_format_features(Tf::Rgb9e5Ufloat, METAL_FEATURES, ALL_SAMPLES);
    assert_eq!(rgb9e5.allowed_usages, SAMPLE_AND_COPY_USAGES);
    assert_eq!(rgb9e5.flags, FF::FILTERABLE);

    // Depth/stencil formats never expose STORAGE_BINDING, FILTERABLE, BLENDABLE, or RESOLVE.
    for fmt in [
        Tf::Stencil8,
        Tf::Depth16Unorm,
        Tf::Depth24Plus,
        Tf::Depth24PlusStencil8,
        Tf::Depth32Float,
        Tf::Depth32FloatStencil8,
    ] {
        let ff = texture_format_features(fmt, METAL_FEATURES, msaa4);
        assert!(ff.allowed_usages.contains(U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT), "{fmt:?}");
        assert!(!ff.allowed_usages.contains(U::STORAGE_BINDING), "{fmt:?}");
        assert_eq!(ff.flags, FF::MULTISAMPLE_X2 | FF::MULTISAMPLE_X4, "{fmt:?}");
    }

    // sRGB and packed 10-10-10-2 formats do not advertise STORAGE_BINDING.
    for fmt in [Tf::Rgba8UnormSrgb, Tf::Bgra8UnormSrgb, Tf::Rgb10a2Unorm, Tf::Rgb10a2Uint] {
        let ff = texture_format_features(fmt, METAL_FEATURES, ALL_SAMPLES);
        assert!(!ff.allowed_usages.contains(U::STORAGE_BINDING), "{fmt:?}");
    }

    // Newly added Sint and Rgb10a2Uint formats are integer (non-filterable, non-blendable, non-resolve).
    for fmt in [
        Tf::Rg8Sint,
        Tf::Rg16Sint,
        Tf::Rgba8Sint,
        Tf::Rgb10a2Uint,
        Tf::Rg32Sint,
        Tf::Rgba16Sint,
        Tf::Rgba32Sint,
    ] {
        let ff = texture_format_features(fmt, METAL_FEATURES, msaa4);
        assert!(!ff.flags.intersects(FF::FILTERABLE | FF::BLENDABLE | FF::MULTISAMPLE_RESOLVE), "{fmt:?}");
        assert!(ff.flags.contains(FF::MULTISAMPLE_X4), "{fmt:?}");
    }
}

#[test]
fn unmapped_and_missing_feature_texture_formats_report_empty_features() {
    use wgpu::{Features as F, TextureFormat as Tf, TextureFormatFeatureFlags as FF, TextureUsages as U};

    for fmt in [
        Tf::NV12,
        Tf::P010,
        Tf::R64Uint,
        Tf::R16Snorm,
        Tf::Rg16Snorm,
        Tf::Rgba16Snorm,
        Tf::R16Unorm,
        Tf::Rg16Unorm,
        Tf::Rgba16Unorm,
    ] {
        // Even with Features::all(), formats not offered in METAL_FEATURES must report empty.
        assert!(!is_supported_texture_format(fmt, F::all()), "{fmt:?}");
        let ff = texture_format_features(fmt, F::all(), ALL_SAMPLES);
        assert_eq!(ff.allowed_usages, U::empty(), "{fmt:?}");
        assert_eq!(ff.flags, FF::empty(), "{fmt:?}");
    }

    // Depth32FloatStencil8 is gated on DEPTH32FLOAT_STENCIL8.
    let no_ds = texture_format_features(Tf::Depth32FloatStencil8, F::empty(), ALL_SAMPLES);
    assert_eq!(no_ds.allowed_usages, U::empty());
    assert_eq!(no_ds.flags, FF::empty());
    let with_ds = texture_format_features(Tf::Depth32FloatStencil8, F::DEPTH32FLOAT_STENCIL8, ALL_SAMPLES);
    assert!(with_ds.allowed_usages.contains(U::RENDER_ATTACHMENT));
}

#[test]
fn all_45_vertex_formats_classified_with_only_float64_unsupported() {
    use wgpu::VertexFormat as V;
    let supported = [
        V::Unorm8, V::Snorm8, V::Uint8, V::Sint8,
        V::Unorm8x2, V::Snorm8x2, V::Uint8x2, V::Sint8x2,
        V::Unorm8x4, V::Snorm8x4, V::Uint8x4, V::Sint8x4,
        V::Unorm16, V::Snorm16, V::Uint16, V::Sint16, V::Float16,
        V::Unorm16x2, V::Snorm16x2, V::Uint16x2, V::Sint16x2, V::Float16x2,
        V::Unorm16x4, V::Snorm16x4, V::Uint16x4, V::Sint16x4, V::Float16x4,
        V::Uint32, V::Sint32, V::Float32,
        V::Uint32x2, V::Sint32x2, V::Float32x2,
        V::Uint32x3, V::Sint32x3, V::Float32x3,
        V::Uint32x4, V::Sint32x4, V::Float32x4,
        V::Unorm10_10_10_2, V::Unorm8x4Bgra,
    ];
    assert_eq!(supported.len(), 41);
    for fmt in supported {
        assert!(is_supported_vertex_format(fmt), "{fmt:?} must be supported");
    }
    for fmt in [V::Float64, V::Float64x2, V::Float64x3, V::Float64x4] {
        assert!(!is_supported_vertex_format(fmt), "{fmt:?} must be unsupported on Metal");
    }
}

#[test]
fn max_color_attachments_and_bytes_per_sample_match_metal_gpu_families() {
    let empty = MetalCapabilities::default();
    assert_eq!(max_color_attachments(empty), 4);
    assert_eq!(max_color_attachment_bytes_per_sample(false, empty), 16);

    let apple1 = MetalCapabilities { apple1: true, ..empty };
    assert_eq!(max_color_attachments(apple1), 4);
    assert_eq!(max_color_attachment_bytes_per_sample(false, apple1), 16);

    let apple2 = MetalCapabilities { apple1: true, apple2: true, ..empty };
    assert_eq!(max_color_attachments(apple2), 8);
    assert_eq!(max_color_attachment_bytes_per_sample(false, apple2), 32);

    let apple_silicon = MetalCapabilities {
        apple1: true, apple2: true, apple3: true, apple6: true, mac2: true, metal3: true, ..empty
    };
    assert_eq!(max_color_attachments(apple_silicon), 8);
    assert_eq!(max_color_attachment_bytes_per_sample(true, apple_silicon), 64);

    let intel_mac2 = MetalCapabilities { mac2: true, ..empty };
    assert_eq!(max_color_attachments(intel_mac2), 8);
    assert_eq!(max_color_attachment_bytes_per_sample(false, intel_mac2), 128);

    let metal3_only = MetalCapabilities { metal3: true, ..empty };
    assert_eq!(max_color_attachments(metal3_only), 8);
}

#[test]
fn timestamp_and_pipeline_statistics_features_gate_by_counter_sampling_caps() {
    use wgpu::Features as F;
    let ts_all = F::TIMESTAMP_QUERY | F::TIMESTAMP_QUERY_INSIDE_ENCODERS | F::TIMESTAMP_QUERY_INSIDE_PASSES;

    // Missing stage-boundary timestamp set disables all timestamp features even if other bits set.
    let no_stage = MetalCapabilities {
        timestamp_query: false,
        timestamp_at_blit_boundary: true,
        timestamp_at_draw_boundary: true,
        timestamp_at_dispatch_boundary: true,
        statistic_counter_set: true,
        ..MetalCapabilities::default()
    };
    assert!(!metal_features(no_stage).intersects(ts_all | F::PIPELINE_STATISTICS_QUERY));

    // Apple Silicon: stage-boundary only -> TIMESTAMP_QUERY + TIMESTAMP_QUERY_INSIDE_ENCODERS.
    let stage_only = MetalCapabilities { timestamp_query: true, ..MetalCapabilities::default() };
    let sf = metal_features(stage_only);
    assert!(sf.contains(F::TIMESTAMP_QUERY | F::TIMESTAMP_QUERY_INSIDE_ENCODERS));
    assert!(!sf.intersects(F::TIMESTAMP_QUERY_INSIDE_PASSES | F::PIPELINE_STATISTICS_QUERY));

    // Draw without dispatch (or vice versa) must NOT advertise TIMESTAMP_QUERY_INSIDE_PASSES.
    let draw_only = MetalCapabilities { timestamp_at_draw_boundary: true, ..stage_only };
    let dispatch_only = MetalCapabilities { timestamp_at_dispatch_boundary: true, ..stage_only };
    assert!(!metal_features(draw_only).contains(F::TIMESTAMP_QUERY_INSIDE_PASSES));
    assert!(!metal_features(dispatch_only).contains(F::TIMESTAMP_QUERY_INSIDE_PASSES));

    // Full desktop AMD/Intel boundary sampling unlocks INSIDE_PASSES, never PIPELINE_STATISTICS.
    let full = MetalCapabilities {
        timestamp_at_blit_boundary: true,
        timestamp_at_draw_boundary: true,
        timestamp_at_dispatch_boundary: true,
        statistic_counter_set: true,
        ..stage_only
    };
    let ff = metal_features(full);
    assert!(ff.contains(ts_all));
    assert!(!ff.contains(F::PIPELINE_STATISTICS_QUERY));
}

#[test]
fn pipeline_cache_gates_on_binary_archive_and_architecture_probe() {
    use wgpu::Features as F;

    // Default / unprobed (pre-macOS 13 or proxy without `architecture` selector): fallback true.
    let unprobed = MetalCapabilities::default();
    assert_eq!(unprobed.binary_archive, None);
    assert!(supports_pipeline_cache(unprobed));
    assert!(metal_features(unprobed).contains(F::PIPELINE_CACHE));

    // Explicitly supported (selector present and non-nil `architecture`).
    let supported = MetalCapabilities {
        mac2: true,
        metal3: true,
        binary_archive: Some(true),
        ..MetalCapabilities::default()
    };
    assert!(supports_pipeline_cache(supported));
    assert!(metal_features(supported).contains(F::PIPELINE_CACHE));

    // Explicitly unsupported (`-[MTLDevice architecture]` returned nil on Intel / paravirtualized
    // macOS GPU, or `newBinaryArchiveWithDescriptor:error:` selector unavailable): must NOT
    // advertise `PIPELINE_CACHE` even on a `Mac2` / `Metal3` device.
    let nil_architecture = MetalCapabilities {
        apple1: true,
        mac2: true,
        metal3: true,
        binary_archive: Some(false),
        ..MetalCapabilities::default()
    };
    assert!(!supports_pipeline_cache(nil_architecture));
    assert!(!metal_features(nil_architecture).contains(F::PIPELINE_CACHE));
    // Other baseline features remain unaffected.
    assert!(metal_features(nil_architecture).contains(BASELINE - F::PIPELINE_CACHE));
}

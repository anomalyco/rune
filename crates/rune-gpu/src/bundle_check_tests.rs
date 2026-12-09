use std::num::{NonZeroU32, NonZeroU64};

use wgpu::{
    BufferUsages, Features, IndexFormat, RenderBundleDepthStencil, RenderBundleEncoderDescriptor,
    TextureFormat,
};

use crate::features::{METAL_FEATURES, SampleCounts};

use super::{
    PassContext, check_bundle_compatible, check_pipeline_compatible, validate_bundle_descriptor,
    validate_immediates, validate_index_buffer, validate_indexed_draw_range,
    validate_vertex_buffer,
};

const ALL_SAMPLES: SampleCounts = SampleCounts {
    x2: true,
    x4: true,
    x8: true,
};

fn desc<'a>(
    colors: &'a [Option<TextureFormat>],
    depth_stencil: Option<RenderBundleDepthStencil>,
    sample_count: u32,
) -> RenderBundleEncoderDescriptor<'a> {
    RenderBundleEncoderDescriptor {
        label: Some("test-bundle"),
        color_formats: colors,
        depth_stencil,
        sample_count,
        multiview: None,
    }
}

#[test]
fn bundle_descriptor_accepts_valid_color_depth_mrt_and_msaa() {
    let ctx = validate_bundle_descriptor(
        &desc(&[Some(TextureFormat::Bgra8UnormSrgb), None, Some(TextureFormat::Rgba16Float)], None, 4),
        8,
        64,
        METAL_FEATURES,
        ALL_SAMPLES,
    )
    .expect("valid MRT + MSAA4 bundle");
    assert_eq!(
        ctx.color_formats(),
        &[Some(TextureFormat::Bgra8UnormSrgb), None, Some(TextureFormat::Rgba16Float)]
    );
    assert_eq!(ctx.depth_stencil, None);
    assert_eq!(ctx.sample_count, 4);
    assert!(ctx.depth_read_only);
    assert!(ctx.stencil_read_only);

    // Depth-only bundle with Stencil8 treats depth as read-only (no depth aspect).
    let stencil_only = validate_bundle_descriptor(
        &desc(
            &[],
            Some(RenderBundleDepthStencil {
                format: TextureFormat::Stencil8,
                depth_read_only: false,
                stencil_read_only: false,
            }),
            1,
        ),
        8,
        64,
        METAL_FEATURES,
        ALL_SAMPLES,
    )
    .expect("valid stencil-only bundle");
    assert!(stencil_only.depth_read_only);
    assert!(!stencil_only.stencil_read_only);

    // Depth32Float-only treats stencil as read-only (no stencil aspect).
    let depth_only = validate_bundle_descriptor(
        &desc(
            &[],
            Some(RenderBundleDepthStencil {
                format: TextureFormat::Depth32Float,
                depth_read_only: false,
                stencil_read_only: false,
            }),
            1,
        ),
        8,
        64,
        METAL_FEATURES,
        ALL_SAMPLES,
    )
    .expect("valid depth-only bundle");
    assert!(!depth_only.depth_read_only);
    assert!(depth_only.stencil_read_only);
}

#[test]
fn bundle_descriptor_rejects_empty_over_limit_and_bad_formats() {
    // No attachments at all (or only None holes).
    assert!(
        validate_bundle_descriptor(&desc(&[], None, 1), 8, 64, METAL_FEATURES, ALL_SAMPLES)
            .unwrap_err()
            .contains("at least one")
    );
    assert!(
        validate_bundle_descriptor(&desc(&[None, None], None, 1), 8, 64, METAL_FEATURES, ALL_SAMPLES)
            .unwrap_err()
            .contains("at least one")
    );

    // Exceeding max_color_attachments (including Apple1's limit of 4).
    let five = [Some(TextureFormat::Rgba8Unorm); 5];
    assert!(
        validate_bundle_descriptor(&desc(&five, None, 1), 4, 64, METAL_FEATURES, ALL_SAMPLES)
            .unwrap_err()
            .contains("exceeding device limit 4")
    );
    let nine = [Some(TextureFormat::Rgba8Unorm); 9];
    assert!(
        validate_bundle_descriptor(&desc(&nine, None, 1), 8, 128, METAL_FEATURES, ALL_SAMPLES)
            .unwrap_err()
            .contains("exceeding device limit 8")
    );

    // Exceeding max_color_attachment_bytes_per_sample (5 * Rgba32Float = 80 > 64).
    let heavy = [Some(TextureFormat::Rgba32Float); 5];
    assert!(
        validate_bundle_descriptor(&desc(&heavy, None, 1), 8, 64, METAL_FEATURES, ALL_SAMPLES)
            .unwrap_err()
            .contains("bytes per sample")
    );

    // Non-color format in color_formats.
    assert!(
        validate_bundle_descriptor(
            &desc(&[Some(TextureFormat::Depth32Float)], None, 1),
            8,
            64,
            METAL_FEATURES,
            ALL_SAMPLES,
        )
        .unwrap_err()
        .contains("not a color format")
    );

    // Non-renderable color formats (Rgb9e5Ufloat, compressed BC1, Rg11b10Ufloat without feature).
    for (fmt, feats) in [
        (TextureFormat::Rgb9e5Ufloat, METAL_FEATURES),
        (TextureFormat::Bc1RgbaUnorm, METAL_FEATURES),
        (TextureFormat::Rg11b10Ufloat, Features::empty()),
    ] {
        assert!(
            validate_bundle_descriptor(&desc(&[Some(fmt)], None, 1), 8, 64, feats, ALL_SAMPLES)
                .unwrap_err()
                .contains("not renderable"),
            "{fmt:?} should be rejected"
        );
    }

    // Non-depth-stencil format in depth_stencil.
    assert!(
        validate_bundle_descriptor(
            &desc(
                &[],
                Some(RenderBundleDepthStencil {
                    format: TextureFormat::Rgba8Unorm,
                    depth_read_only: false,
                    stencil_read_only: false,
                }),
                1,
            ),
            8,
            64,
            METAL_FEATURES,
            ALL_SAMPLES,
        )
        .unwrap_err()
        .contains("neither depth nor stencil")
    );

    // Feature-gated Depth32FloatStencil8 without feature enabled.
    assert!(
        validate_bundle_descriptor(
            &desc(
                &[],
                Some(RenderBundleDepthStencil {
                    format: TextureFormat::Depth32FloatStencil8,
                    depth_read_only: false,
                    stencil_read_only: false,
                }),
                1,
            ),
            8,
            64,
            Features::empty(),
            ALL_SAMPLES,
        )
        .unwrap_err()
        .contains("not supported")
    );

    // Invalid or unsupported sample counts.
    for bad_samples in [0u32, 3, 5, 16] {
        assert!(
            validate_bundle_descriptor(
                &desc(&[Some(TextureFormat::Rgba8Unorm)], None, bad_samples),
                8,
                64,
                METAL_FEATURES,
                ALL_SAMPLES,
            )
            .is_err()
        );
    }
    let no_x8 = SampleCounts { x2: true, x4: true, x8: false };
    assert!(
        validate_bundle_descriptor(
            &desc(&[Some(TextureFormat::Rgba8Unorm)], None, 8),
            8,
            64,
            METAL_FEATURES,
            no_x8,
        )
        .unwrap_err()
        .contains("sample_count 8")
    );

    // Multiview rejected when feature is absent.
    let mut mv = desc(&[Some(TextureFormat::Rgba8Unorm)], None, 1);
    mv.multiview = NonZeroU32::new(0b11);
    assert!(
        validate_bundle_descriptor(&mv, 8, 64, METAL_FEATURES, ALL_SAMPLES)
            .unwrap_err()
            .contains("MULTIVIEW")
    );
}

#[test]
fn pipeline_and_bundle_compatibility_checks_match_webgpu() {
    let rw_bundle = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        false,
        false,
    );
    let ro_bundle = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        true,
        true,
    );
    let matching_pipe = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        false,
        false,
    );

    assert!(check_pipeline_compatible(&rw_bundle, &matching_pipe, true, true).is_ok());
    assert!(check_pipeline_compatible(&ro_bundle, &matching_pipe, false, false).is_ok());
    assert!(check_pipeline_compatible(&ro_bundle, &matching_pipe, true, false).is_err());
    assert!(check_pipeline_compatible(&ro_bundle, &matching_pipe, false, true).is_err());

    // Format, trailing None, depth format, and sample count mismatches.
    let diff_color = PassContext::new(
        &[Some(TextureFormat::Bgra8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        false,
        false,
    );
    assert!(check_pipeline_compatible(&rw_bundle, &diff_color, false, false).is_err());
    let trailing_none = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm), None],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        false,
        false,
    );
    assert!(check_pipeline_compatible(&rw_bundle, &trailing_none, false, false).is_err());
    let diff_samples = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        4,
        None,
        false,
        false,
    );
    assert!(check_pipeline_compatible(&rw_bundle, &diff_samples, false, false).is_err());

    // Read-only bundle works in both read-write and read-only passes; writable bundle only in rw.
    assert!(check_bundle_compatible(&rw_bundle, &ro_bundle).is_ok());
    assert!(check_bundle_compatible(&ro_bundle, &ro_bundle).is_ok());
    assert!(check_bundle_compatible(&rw_bundle, &rw_bundle).is_ok());
    assert!(check_bundle_compatible(&ro_bundle, &rw_bundle).is_err());
    let depth_ro_pass = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        true,
        false,
    );
    let stencil_only_rw = PassContext::new(
        &[Some(TextureFormat::Rgba8Unorm)],
        Some(TextureFormat::Depth24PlusStencil8),
        1,
        None,
        true,
        false,
    );
    assert!(check_bundle_compatible(&depth_ro_pass, &stencil_only_rw).is_ok());
}

#[test]
fn index_vertex_and_immediate_validators_cover_alignment_usage_and_bounds() {
    assert_eq!(validate_index_buffer(BufferUsages::INDEX, IndexFormat::Uint16, 2, None, 12), Ok(5));
    assert_eq!(
        validate_index_buffer(BufferUsages::INDEX, IndexFormat::Uint32, 4, NonZeroU64::new(12), 20),
        Ok(3)
    );
    assert!(validate_index_buffer(BufferUsages::VERTEX, IndexFormat::Uint16, 0, None, 12).is_err());
    assert!(validate_index_buffer(BufferUsages::INDEX, IndexFormat::Uint16, 1, None, 12).is_err());
    assert!(validate_index_buffer(BufferUsages::INDEX, IndexFormat::Uint32, 2, None, 12).is_err());
    assert!(validate_index_buffer(BufferUsages::INDEX, IndexFormat::Uint16, 14, None, 12).is_err());
    assert!(
        validate_index_buffer(BufferUsages::INDEX, IndexFormat::Uint32, 8, NonZeroU64::new(8), 12)
            .is_err()
    );

    assert!(validate_indexed_draw_range(&(0..5), 5).is_ok());
    assert!(validate_indexed_draw_range(&(5..5), 5).is_ok());
    assert!(validate_indexed_draw_range(&(2..6), 5).is_err());
    assert!(validate_indexed_draw_range(&(6..6), 5).is_err());

    assert!(validate_vertex_buffer(BufferUsages::VERTEX, 0, None, 16).is_ok());
    assert!(validate_vertex_buffer(BufferUsages::VERTEX, 4, NonZeroU64::new(12), 16).is_ok());
    assert!(validate_vertex_buffer(BufferUsages::INDEX, 0, None, 16).is_err());
    assert!(validate_vertex_buffer(BufferUsages::VERTEX, 2, None, 16).is_err());
    assert!(validate_vertex_buffer(BufferUsages::VERTEX, 20, None, 16).is_err());
    assert!(validate_vertex_buffer(BufferUsages::VERTEX, 8, NonZeroU64::new(12), 16).is_err());

    assert!(validate_immediates(0, 16, 16, 4096).is_ok());
    assert!(validate_immediates(4, 0, 16, 4096).is_ok());
    assert!(validate_immediates(2, 4, 16, 4096).is_err());
    assert!(validate_immediates(0, 2, 16, 4096).is_err());
    assert!(validate_immediates(12, 8, 16, 4096).is_err());
    assert!(validate_immediates(u32::MAX - 3, 8, u32::MAX, 4096).is_err());
}

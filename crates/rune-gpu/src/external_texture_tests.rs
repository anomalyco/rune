use super::{
    ExternalTextureParams, PARAMS_BYTES, PlaneInfo, allocate_external_texture_slots,
    expand_plane_indices, expected_plane_components, require_feature,
    validate_bind_group_layout_entry, validate_create_external_texture,
    validate_texture_view_binding,
};

fn read_f32(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

fn sample_desc(format: crate::types::ExternalTextureFormat) -> crate::ExternalTextureDescriptor<'static> {
    crate::ExternalTextureDescriptor {
        label: Some("video-frame"),
        width: 1920,
        height: 1080,
        format,
        yuv_conversion_matrix: [
            1.164, 1.164, 1.164, 0.0,
            0.0, -0.213, 2.112, 0.0,
            1.793, -0.533, 0.0, 0.0,
            -0.969, 0.300, -1.129, 1.0,
        ],
        gamut_conversion_matrix: [
            0.822, 0.033, 0.017,
            0.177, 0.966, 0.072,
            0.001, 0.001, 0.911,
        ],
        src_transfer_function: crate::types::ExternalTextureTransferFunction {
            a: 1.099,
            b: 0.018,
            g: 2.222,
            k: 4.5,
        },
        dst_transfer_function: crate::types::ExternalTextureTransferFunction {
            a: 1.055,
            b: 0.0031308,
            g: 2.4,
            k: 12.92,
        },
        sample_transform: [0.5, 0.0, 0.0, -0.5, 0.25, 0.75],
        load_transform: [1.0, 0.0, 0.0, -1.0, 0.0, 1079.0],
    }
}

fn plane_2d(format: crate::types::TextureFormat) -> PlaneInfo {
    PlaneInfo {
        format,
        aspect: crate::types::TextureAspect::All,
        dimension: crate::types::TextureViewDimension::D2,
        sample_count: 1,
        mip_level_count: 1,
        usage: crate::types::TextureUsages::TEXTURE_BINDING,
    }
}

#[test]
fn params_from_desc_packs_exact_naga_208_byte_layout() {
    let desc = sample_desc(crate::types::ExternalTextureFormat::Nv12);
    let params = ExternalTextureParams::from_desc(&desc);
    let bytes = params.to_bytes();
    assert_eq!(bytes.len(), PARAMS_BYTES);

    // 0..64: yuv_conversion_matrix (4x4 column-major)
    for (i, &expected) in desc.yuv_conversion_matrix.iter().enumerate() {
        assert_eq!(read_f32(&bytes, i * 4), expected, "yuv[{i}]");
    }

    // 64..112: gamut_conversion_matrix (3x3 column-major with 0.0 pad after each column)
    let expected_gamut = [
        0.822, 0.033, 0.017, 0.0,
        0.177, 0.966, 0.072, 0.0,
        0.001, 0.001, 0.911, 0.0,
    ];
    for (i, &expected) in expected_gamut.iter().enumerate() {
        assert_eq!(read_f32(&bytes, 64 + i * 4), expected, "gamut[{i}]");
    }

    // 112..128: src_transfer_function
    assert_eq!(read_f32(&bytes, 112), 1.099);
    assert_eq!(read_f32(&bytes, 116), 0.018);
    assert_eq!(read_f32(&bytes, 120), 2.222);
    assert_eq!(read_f32(&bytes, 124), 4.5);

    // 128..144: dst_transfer_function
    assert_eq!(read_f32(&bytes, 128), 1.055);
    assert_eq!(read_f32(&bytes, 132), 0.0031308);
    assert_eq!(read_f32(&bytes, 136), 2.4);
    assert_eq!(read_f32(&bytes, 140), 12.92);

    // 144..168: sample_transform (mat3x2<f32>)
    for (i, &expected) in desc.sample_transform.iter().enumerate() {
        assert_eq!(read_f32(&bytes, 144 + i * 4), expected, "sample[{i}]");
    }

    // 168..192: load_transform (mat3x2<f32>)
    for (i, &expected) in desc.load_transform.iter().enumerate() {
        assert_eq!(read_f32(&bytes, 168 + i * 4), expected, "load[{i}]");
    }

    // 192..200: size
    assert_eq!(read_u32(&bytes, 192), 1920);
    assert_eq!(read_u32(&bytes, 196), 1080);

    // 200..204: num_planes
    assert_eq!(read_u32(&bytes, 200), 2);

    // 204..208: trailing zero padding
    assert_eq!(&bytes[204..208], &[0, 0, 0, 0]);
}

#[test]
fn params_num_planes_and_zero_size_sentinel() {
    let mut rgba = sample_desc(crate::types::ExternalTextureFormat::Rgba);
    rgba.width = 0;
    rgba.height = 0;
    let rgba_bytes = ExternalTextureParams::from_desc(&rgba).to_bytes();
    assert_eq!(read_u32(&rgba_bytes, 192), 0);
    assert_eq!(read_u32(&rgba_bytes, 196), 0);
    assert_eq!(read_u32(&rgba_bytes, 200), 1);

    let yu12 = sample_desc(crate::types::ExternalTextureFormat::Yu12);
    let yu12_bytes = ExternalTextureParams::from_desc(&yu12).to_bytes();
    assert_eq!(read_u32(&yu12_bytes, 200), 3);
}

#[test]
fn default_params_for_texture_view_are_identity_single_plane() {
    let bytes = ExternalTextureParams::default_for_texture_view().to_bytes();
    assert_eq!(bytes.len(), PARAMS_BYTES);
    let expected_yuv = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    for (i, &v) in expected_yuv.iter().enumerate() {
        assert_eq!(read_f32(&bytes, i * 4), v);
    }
    let expected_gamut = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
    ];
    for (i, &v) in expected_gamut.iter().enumerate() {
        assert_eq!(read_f32(&bytes, 64 + i * 4), v);
    }
    // src_tf and dst_tf are Default { a: 1, b: 1, g: 1, k: 1 }
    for offset in [112, 116, 120, 124, 128, 132, 136, 140] {
        assert_eq!(read_f32(&bytes, offset), 1.0);
    }
    let expected_affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for (i, &v) in expected_affine.iter().enumerate() {
        assert_eq!(read_f32(&bytes, 144 + i * 4), v);
        assert_eq!(read_f32(&bytes, 168 + i * 4), v);
    }
    assert_eq!(read_u32(&bytes, 192), 0);
    assert_eq!(read_u32(&bytes, 196), 0);
    assert_eq!(read_u32(&bytes, 200), 1);
    assert_eq!(&bytes[204..208], &[0, 0, 0, 0]);
}

#[test]
fn require_feature_checks_external_texture_bit() {
    let err = require_feature(crate::types::Features::empty(), "test").unwrap_err();
    assert!(err.contains("external textures"));
    assert!(err.contains("EXTERNAL_TEXTURE"));
    assert!(require_feature(crate::types::Features::EXTERNAL_TEXTURE, "test").is_ok());
}

#[test]
fn expected_plane_components_matches_format_table() {
    use crate::types::ExternalTextureFormat as F;
    assert_eq!(expected_plane_components(F::Rgba, 0), Some(4));
    assert_eq!(expected_plane_components(F::Rgba, 1), None);
    assert_eq!(expected_plane_components(F::Nv12, 0), Some(1));
    assert_eq!(expected_plane_components(F::Nv12, 1), Some(2));
    assert_eq!(expected_plane_components(F::Nv12, 2), None);
    assert_eq!(expected_plane_components(F::Yu12, 0), Some(1));
    assert_eq!(expected_plane_components(F::Yu12, 1), Some(1));
    assert_eq!(expected_plane_components(F::Yu12, 2), Some(1));
    assert_eq!(expected_plane_components(F::Yu12, 3), None);
}

#[test]
fn validate_create_accepts_rgba_nv12_p010_and_yu12_planes() {
    use crate::types::{ExternalTextureFormat as EF, Features as F, TextureFormat as TF};
    let ext = F::EXTERNAL_TEXTURE;

    for fmt in [
        TF::Rgba8Unorm,
        TF::Bgra8Unorm,
        TF::Rgba8UnormSrgb,
        TF::Bgra8UnormSrgb,
        TF::Rgba16Float,
        TF::Rgba16Unorm,
        TF::Rgb10a2Unorm,
    ] {
        assert!(
            validate_create_external_texture(ext, &sample_desc(EF::Rgba), &[plane_2d(fmt)], "rgba").is_ok(),
            "{fmt:?} should be valid for Rgba external texture",
        );
    }

    // NV12 (8-bit), P010 (16-bit unorm CoreVideo planes), and 16-bit float planes.
    for (y, uv) in [
        (TF::R8Unorm, TF::Rg8Unorm),
        (TF::R16Unorm, TF::Rg16Unorm),
        (TF::R16Float, TF::Rg16Float),
    ] {
        assert!(
            validate_create_external_texture(ext, &sample_desc(EF::Nv12), &[plane_2d(y), plane_2d(uv)], "nv12")
                .is_ok(),
            "({y:?}, {uv:?}) should be valid for Nv12 external texture",
        );
    }

    // Float32 planes are accepted iff FLOAT32_FILTERABLE is enabled.
    let f32_planes = [plane_2d(TF::R32Float), plane_2d(TF::Rg32Float)];
    assert!(validate_create_external_texture(ext, &sample_desc(EF::Nv12), &f32_planes, "f32-off").is_err());
    assert!(
        validate_create_external_texture(
            ext | F::FLOAT32_FILTERABLE,
            &sample_desc(EF::Nv12),
            &f32_planes,
            "f32-on",
        )
        .is_ok()
    );

    // YU12 (tri-planar 8-bit and 16-bit).
    for fmt in [TF::R8Unorm, TF::R16Unorm] {
        let planes = [plane_2d(fmt), plane_2d(fmt), plane_2d(fmt)];
        assert!(validate_create_external_texture(ext, &sample_desc(EF::Yu12), &planes, "yu12").is_ok());
    }
}

#[test]
fn validate_create_rejects_invalid_feature_counts_formats_and_usages() {
    use crate::types::{ExternalTextureFormat as EF, Features as F, TextureAspect, TextureFormat as TF, TextureViewDimension as D};
    let ext = F::EXTERNAL_TEXTURE;

    // Missing feature checked even if plane slice is empty.
    let err = validate_create_external_texture(F::empty(), &sample_desc(EF::Nv12), &[], "no-feat").unwrap_err();
    assert!(err.contains("EXTERNAL_TEXTURE"));

    // Wrong plane counts.
    assert!(validate_create_external_texture(ext, &sample_desc(EF::Rgba), &[], "rgba-0").is_err());
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Rgba),
            &[plane_2d(TF::Rgba8Unorm), plane_2d(TF::Rgba8Unorm)],
            "rgba-2",
        )
        .is_err()
    );
    assert!(
        validate_create_external_texture(ext, &sample_desc(EF::Nv12), &[plane_2d(TF::R8Unorm)], "nv12-1").is_err()
    );
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Nv12),
            &[plane_2d(TF::R8Unorm), plane_2d(TF::Rg8Unorm), plane_2d(TF::R8Unorm)],
            "nv12-3",
        )
        .is_err()
    );
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Yu12),
            &[plane_2d(TF::R8Unorm), plane_2d(TF::R8Unorm)],
            "yu12-2",
        )
        .is_err()
    );

    // Wrong component counts.
    assert!(validate_create_external_texture(ext, &sample_desc(EF::Rgba), &[plane_2d(TF::Rg8Unorm)], "c2").is_err());
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Nv12),
            &[plane_2d(TF::Rgba8Unorm), plane_2d(TF::Rg8Unorm)],
            "y-rgba",
        )
        .is_err()
    );
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Nv12),
            &[plane_2d(TF::R8Unorm), plane_2d(TF::R8Unorm)],
            "uv-r8",
        )
        .is_err()
    );
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Yu12),
            &[plane_2d(TF::R8Unorm), plane_2d(TF::R8Unorm), plane_2d(TF::Rg8Unorm)],
            "v-rg8",
        )
        .is_err()
    );

    // Non-filterable / integer / depth / stencil / combined-aspect / raw planar formats.
    for bad in [TF::R8Uint, TF::R8Sint, TF::Depth32Float, TF::Stencil8, TF::Depth24PlusStencil8] {
        assert!(
            validate_create_external_texture(
                ext,
                &sample_desc(EF::Nv12),
                &[plane_2d(bad), plane_2d(TF::Rg8Unorm)],
                "bad-sample",
            )
            .is_err(),
            "{bad:?} must be rejected",
        );
    }
    let mut nv12_plane0 = plane_2d(TF::NV12);
    nv12_plane0.aspect = TextureAspect::Plane0;
    assert!(
        validate_create_external_texture(
            ext,
            &sample_desc(EF::Nv12),
            &[nv12_plane0, plane_2d(TF::Rg8Unorm)],
            "raw-nv12",
        )
        .is_err()
    );

    // Multisampled plane.
    let mut msaa = plane_2d(TF::Rgba8Unorm);
    msaa.sample_count = 4;
    assert!(validate_create_external_texture(ext, &sample_desc(EF::Rgba), &[msaa], "msaa").is_err());

    // Non-2D view dimensions.
    for dim in [D::D1, D::D2Array, D::Cube, D::CubeArray, D::D3] {
        let mut p = plane_2d(TF::Rgba8Unorm);
        p.dimension = dim;
        assert!(
            validate_create_external_texture(ext, &sample_desc(EF::Rgba), &[p], "dim").is_err(),
            "{dim:?} must be rejected",
        );
    }

    // Missing TEXTURE_BINDING usage.
    let mut no_bind = plane_2d(TF::Rgba8Unorm);
    no_bind.usage = crate::types::TextureUsages::COPY_SRC | crate::types::TextureUsages::RENDER_ATTACHMENT;
    assert!(validate_create_external_texture(ext, &sample_desc(EF::Rgba), &[no_bind], "usage").is_err());
}

#[test]
fn validate_direct_texture_view_binding_matches_webgpu_rules() {
    use crate::types::{TextureFormat as TF, TextureViewDimension as D};
    for ok_fmt in [TF::Rgba8Unorm, TF::Bgra8Unorm, TF::Rgba16Float] {
        assert!(validate_texture_view_binding(0, plane_2d(ok_fmt), "bg").is_ok());
    }
    for bad_fmt in [TF::Rgba8UnormSrgb, TF::Bgra8UnormSrgb, TF::R8Unorm, TF::Rgb10a2Unorm, TF::Rgba32Float] {
        assert!(validate_texture_view_binding(0, plane_2d(bad_fmt), "bg").is_err(), "{bad_fmt:?}");
    }
    let mut mips = plane_2d(TF::Rgba8Unorm);
    mips.mip_level_count = 2;
    assert!(validate_texture_view_binding(0, mips, "bg").is_err());

    let mut msaa = plane_2d(TF::Rgba8Unorm);
    msaa.sample_count = 2;
    assert!(validate_texture_view_binding(0, msaa, "bg").is_err());

    let mut arr = plane_2d(TF::Rgba8Unorm);
    arr.dimension = D::D2Array;
    assert!(validate_texture_view_binding(0, arr, "bg").is_err());

    let mut no_usage = plane_2d(TF::Rgba8Unorm);
    no_usage.usage = crate::types::TextureUsages::COPY_DST;
    assert!(validate_texture_view_binding(0, no_usage, "bg").is_err());
}

#[test]
fn validate_bgl_entry_enforces_feature_and_rejects_binding_arrays() {
    let mut entry = crate::types::BindGroupLayoutEntry {
        binding: 3,
        visibility: crate::types::ShaderStages::FRAGMENT,
        ty: crate::types::BindingType::ExternalTexture,
        count: None,
    };
    assert!(validate_bind_group_layout_entry(crate::types::Features::empty(), &entry, "bgl").is_err());
    assert!(validate_bind_group_layout_entry(crate::types::Features::EXTERNAL_TEXTURE, &entry, "bgl").is_ok());
    entry.count = std::num::NonZeroU32::new(2);
    assert!(validate_bind_group_layout_entry(crate::types::Features::EXTERNAL_TEXTURE, &entry, "bgl").is_err());

    let non_ext = crate::types::BindGroupLayoutEntry {
        binding: 0,
        visibility: crate::types::ShaderStages::FRAGMENT,
        ty: crate::types::BindingType::Sampler(crate::types::SamplerBindingType::Filtering),
        count: None,
    };
    assert!(validate_bind_group_layout_entry(crate::types::Features::empty(), &non_ext, "bgl").is_ok());
}

#[test]
fn plane_expansion_and_slot_allocation_cover_bounds() {
    assert_eq!(expand_plane_indices(0), None);
    assert_eq!(expand_plane_indices(1), Some([0, 0, 0]));
    assert_eq!(expand_plane_indices(2), Some([0, 1, 0]));
    assert_eq!(expand_plane_indices(3), Some([0, 1, 2]));
    assert_eq!(expand_plane_indices(4), None);

    assert_eq!(allocate_external_texture_slots(0, 0), Some(([0, 1, 2], 0, 3, 1)));
    assert_eq!(allocate_external_texture_slots(4, 2), Some(([4, 5, 6], 2, 7, 3)));
    assert_eq!(allocate_external_texture_slots(252, 254), Some(([252, 253, 254], 254, 255, 255)));
    assert_eq!(allocate_external_texture_slots(253, 0), None);
    assert_eq!(allocate_external_texture_slots(254, 0), None);
    assert_eq!(allocate_external_texture_slots(255, 0), None);
    assert_eq!(allocate_external_texture_slots(0, 255), None);
}

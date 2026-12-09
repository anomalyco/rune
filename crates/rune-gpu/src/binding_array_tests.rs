//! Cross-platform deterministic unit tests for Metal binding-array feature gating, hardware
//! limits, and WebGPU/wgpu 30.0.1 validation rules (`#4571`).

#![forbid(unsafe_code)]

use std::num::{NonZeroU32, NonZeroU64};

use wgpu::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferUsages, Features,
    SamplerBindingType, ShaderStages, StorageTextureAccess, TextureAspect, TextureFormat,
    TextureSampleType, TextureUsages, TextureViewDimension,
};

use super::{
    ARGUMENT_ENTRY_BYTES, BUFFER_BINDING_ARRAY_MIN_MSL, BindingArrayLimits,
    METAL_BINDING_ARRAY_FEATURES, TEXTURE_BINDING_ARRAY_MIN_MSL, TextureArrayElemInfo,
    argument_buffer_byte_len, binding_array_naga_count, max_elements_per_shader_stage,
    max_sampler_elements_per_shader_stage, required_features_for_entry, validate_array_binding_len,
    validate_buffer_array_element, validate_layout_entries, validate_pipeline_layout_entries,
    validate_single_binding_expected, validate_texture_array_element,
};
use crate::features::{
    METAL_FEATURES, MetalCapabilities, metal_features, supports_buffer_binding_array,
    supports_storage_resource_binding_array, supports_texture_binding_array,
};

fn nz(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("non-zero test count")
}

fn nz64(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).expect("non-zero test size")
}

fn tex_entry(binding: u32, visibility: ShaderStages, count: Option<u32>) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Texture {
            sample_type: TextureSampleType::Float { filterable: true },
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
        count: count.map(nz),
    }
}

fn sampler_entry(
    binding: u32,
    visibility: ShaderStages,
    count: Option<u32>,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Sampler(SamplerBindingType::Filtering),
        count: count.map(nz),
    }
}

fn storage_tex_entry(
    binding: u32,
    visibility: ShaderStages,
    view_dimension: TextureViewDimension,
    count: Option<u32>,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::StorageTexture {
            access: StorageTextureAccess::WriteOnly,
            format: TextureFormat::Rgba8Unorm,
            view_dimension,
        },
        count: count.map(nz),
    }
}

fn buf_entry(
    binding: u32,
    visibility: ShaderStages,
    ty: BufferBindingType,
    has_dynamic_offset: bool,
    min_binding_size: Option<u64>,
    count: Option<u32>,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size: min_binding_size.map(nz64),
        },
        count: count.map(nz),
    }
}

#[test]
fn feature_constants_and_gating_match_wgpu_hal_30_0_1() {
    assert_eq!(ARGUMENT_ENTRY_BYTES, 8);
    assert_eq!(TEXTURE_BINDING_ARRAY_MIN_MSL, (3, 0));
    assert_eq!(BUFFER_BINDING_ARRAY_MIN_MSL, (2, 0));
    assert!(METAL_FEATURES.contains(METAL_BINDING_ARRAY_FEATURES));
    assert!(!METAL_FEATURES.contains(Features::UNIFORM_BUFFER_BINDING_ARRAYS));
    assert!(!METAL_FEATURES.contains(Features::ACCELERATION_STRUCTURE_BINDING_ARRAY));

    // Apple Silicon M3 Max (Apple9 + Mac2 + Metal3 + Tier 2 + MSL 4.0): all 6 features.
    let m3_max = MetalCapabilities {
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: true,
        apple9: true,
        mac2: true,
        metal3: true,
        argument_buffers_tier2: true,
        msl_version: (4, 0),
        ..MetalCapabilities::default()
    };
    assert!(supports_texture_binding_array(m3_max));
    assert!(supports_buffer_binding_array(m3_max));
    assert!(supports_storage_resource_binding_array(m3_max));
    assert!(metal_features(m3_max).contains(METAL_BINDING_ARRAY_FEATURES));

    // Tier 1 GPU (e.g., Apple5 / A12 or virtual Metal Tier 1): zero binding-array features.
    let tier1 = MetalCapabilities {
        argument_buffers_tier2: false,
        ..m3_max
    };
    assert!(!supports_texture_binding_array(tier1));
    assert!(!supports_buffer_binding_array(tier1));
    assert!(!supports_storage_resource_binding_array(tier1));
    assert!(!metal_features(tier1).intersects(METAL_BINDING_ARRAY_FEATURES));

    // Tier 2 GPU with MSL 2.4 (< 3.0): only BUFFER_BINDING_ARRAY is advertised.
    let msl_2_4 = MetalCapabilities {
        msl_version: (2, 4),
        ..m3_max
    };
    assert!(!supports_texture_binding_array(msl_2_4));
    assert!(supports_buffer_binding_array(msl_2_4));
    assert!(!supports_storage_resource_binding_array(msl_2_4));
    assert_eq!(
        metal_features(msl_2_4) & METAL_BINDING_ARRAY_FEATURES,
        Features::BUFFER_BINDING_ARRAY,
    );

    // Tier 2 GPU with Apple3 (arrays of textures) but without Apple6/Mac2/Metal3 (no writable
    // texture arrays): offers TEXTURE/BUFFER/non-uniform/partially-bound, NOT STORAGE_RESOURCE.
    let apple3_tier2 = MetalCapabilities {
        apple1: true,
        apple2: true,
        apple3: true,
        argument_buffers_tier2: true,
        msl_version: (3, 0),
        ..MetalCapabilities::default()
    };
    assert!(supports_texture_binding_array(apple3_tier2));
    assert!(supports_buffer_binding_array(apple3_tier2));
    assert!(!supports_storage_resource_binding_array(apple3_tier2));
    assert_eq!(
        metal_features(apple3_tier2) & METAL_BINDING_ARRAY_FEATURES,
        METAL_BINDING_ARRAY_FEATURES - Features::STORAGE_RESOURCE_BINDING_ARRAY,
    );

    // Tier 2 Intel/AMD Mac2 GPU with MSL 3.1: offers all 6 features.
    let mac2_tier2 = MetalCapabilities {
        mac2: true,
        argument_buffers_tier2: true,
        msl_version: (3, 1),
        ..MetalCapabilities::default()
    };
    assert!(metal_features(mac2_tier2).contains(METAL_BINDING_ARRAY_FEATURES));

    // Tier 2 with no Apple3/Mac2/Metal3 family: only BUFFER_BINDING_ARRAY (no texture arrays).
    let bare_tier2 = MetalCapabilities {
        argument_buffers_tier2: true,
        msl_version: (3, 0),
        ..MetalCapabilities::default()
    };
    assert_eq!(
        metal_features(bare_tier2) & METAL_BINDING_ARRAY_FEATURES,
        Features::BUFFER_BINDING_ARRAY,
    );

    // Tier 2 with MSL < 2.0: none.
    let msl_1_2 = MetalCapabilities {
        argument_buffers_tier2: true,
        msl_version: (1, 2),
        ..m3_max
    };
    assert!(!metal_features(msl_1_2).intersects(METAL_BINDING_ARRAY_FEATURES));
}

#[test]
fn hardware_limits_match_metal_feature_set_tables() {
    let empty = MetalCapabilities::default();
    assert_eq!(max_elements_per_shader_stage(false, empty), 31);
    assert_eq!(max_elements_per_shader_stage(true, empty), 96);
    assert_eq!(
        max_elements_per_shader_stage(
            false,
            MetalCapabilities {
                argument_buffers_tier2: true,
                ..empty
            }
        ),
        1_000_000
    );

    assert_eq!(max_sampler_elements_per_shader_stage(false, empty), 16);
    assert_eq!(
        max_sampler_elements_per_shader_stage(
            false,
            MetalCapabilities {
                apple6: true,
                ..empty
            }
        ),
        128
    );
    assert_eq!(
        max_sampler_elements_per_shader_stage(true, empty),
        1024
    );
    assert_eq!(
        max_sampler_elements_per_shader_stage(
            false,
            MetalCapabilities {
                mac2: true,
                ..empty
            }
        ),
        1024
    );
    assert_eq!(
        max_sampler_elements_per_shader_stage(
            true,
            MetalCapabilities {
                apple9: true,
                mac2: true,
                ..empty
            }
        ),
        500_000
    );
}

#[test]
fn required_features_for_every_binding_type_variant() {
    assert_eq!(
        required_features_for_entry(&tex_entry(0, ShaderStages::FRAGMENT, Some(4)).ty, 0, "bgl")
            .unwrap(),
        Features::TEXTURE_BINDING_ARRAY,
    );
    assert_eq!(
        required_features_for_entry(
            &sampler_entry(1, ShaderStages::FRAGMENT, Some(4)).ty,
            1,
            "bgl"
        )
        .unwrap(),
        Features::TEXTURE_BINDING_ARRAY,
    );
    assert_eq!(
        required_features_for_entry(
            &storage_tex_entry(2, ShaderStages::COMPUTE, TextureViewDimension::D2, Some(4)).ty,
            2,
            "bgl"
        )
        .unwrap(),
        Features::TEXTURE_BINDING_ARRAY | Features::STORAGE_RESOURCE_BINDING_ARRAY,
    );
    assert_eq!(
        required_features_for_entry(
            &buf_entry(3, ShaderStages::VERTEX, BufferBindingType::Uniform, false, None, Some(4))
                .ty,
            3,
            "bgl"
        )
        .unwrap(),
        Features::BUFFER_BINDING_ARRAY,
    );
    assert_eq!(
        required_features_for_entry(
            &buf_entry(
                4,
                ShaderStages::COMPUTE,
                BufferBindingType::Storage { read_only: true },
                false,
                None,
                Some(4)
            )
            .ty,
            4,
            "bgl"
        )
        .unwrap(),
        Features::BUFFER_BINDING_ARRAY | Features::STORAGE_RESOURCE_BINDING_ARRAY,
    );
    let dyn_err = required_features_for_entry(
        &buf_entry(5, ShaderStages::COMPUTE, BufferBindingType::Uniform, true, None, Some(4)).ty,
        5,
        "bgl",
    )
    .unwrap_err();
    assert!(dyn_err.contains("dynamic offsets"), "{dyn_err}");

    let ext_err = required_features_for_entry(&BindingType::ExternalTexture, 6, "bgl").unwrap_err();
    assert!(ext_err.contains("external textures"), "{ext_err}");

    let tlas_err = required_features_for_entry(
        &BindingType::AccelerationStructure {
            vertex_return: false,
        },
        7,
        "bgl",
    )
    .unwrap_err();
    assert!(tlas_err.contains("acceleration structures"), "{tlas_err}");
}

#[test]
fn layout_validation_checks_features_duplicates_cube_storage_and_per_stage_limits() {
    let lim = BindingArrayLimits {
        max_elements_per_shader_stage: 64,
        max_sampler_elements_per_shader_stage: 16,
    };

    // Valid 64-texture binding array passes with TEXTURE_BINDING_ARRAY.
    let e64 = [tex_entry(0, ShaderStages::FRAGMENT, Some(64))];
    assert!(validate_layout_entries(&e64, Features::TEXTURE_BINDING_ARRAY, lim, "bgl").is_ok());

    // Missing feature fails cleanly with feature name.
    let err = validate_layout_entries(&e64, Features::empty(), lim, "bgl").unwrap_err();
    assert!(err.contains("TEXTURE_BINDING_ARRAY"), "{err}");

    // Storage texture array without STORAGE_RESOURCE_BINDING_ARRAY fails.
    let st = [storage_tex_entry(0, ShaderStages::COMPUTE, TextureViewDimension::D2, Some(4))];
    let err = validate_layout_entries(&st, Features::TEXTURE_BINDING_ARRAY, lim, "bgl").unwrap_err();
    assert!(err.contains("STORAGE_RESOURCE_BINDING_ARRAY"), "{err}");
    assert!(
        validate_layout_entries(
            &st,
            Features::TEXTURE_BINDING_ARRAY | Features::STORAGE_RESOURCE_BINDING_ARRAY,
            lim,
            "bgl"
        )
        .is_ok()
    );

    // Cube / CubeArray storage texture binding array fails.
    for dim in [TextureViewDimension::Cube, TextureViewDimension::CubeArray] {
        let cube = [storage_tex_entry(0, ShaderStages::COMPUTE, dim, Some(2))];
        let err = validate_layout_entries(&cube, METAL_BINDING_ARRAY_FEATURES, lim, "bgl")
            .unwrap_err();
        assert!(err.contains("view dimension"), "{err}");
    }

    // Duplicate binding fails.
    let dup = [
        tex_entry(2, ShaderStages::FRAGMENT, None),
        sampler_entry(2, ShaderStages::FRAGMENT, None),
    ];
    let err = validate_layout_entries(&dup, Features::empty(), lim, "bgl").unwrap_err();
    assert!(err.contains("duplicate"), "{err}");

    // Default limit of 0 rejects any binding array with stage visibility.
    let err = validate_layout_entries(
        &e64,
        Features::TEXTURE_BINDING_ARRAY,
        BindingArrayLimits::default(),
        "bgl",
    )
    .unwrap_err();
    assert!(
        err.contains("max_binding_array_elements_per_shader_stage"),
        "{err}"
    );

    // Count 65 exceeds 64.
    let e65 = [tex_entry(0, ShaderStages::VERTEX, Some(65))];
    assert!(validate_layout_entries(&e65, Features::TEXTURE_BINDING_ARRAY, lim, "bgl").is_err());

    // Sampler arrays count against BOTH sampler limit AND total element limit (wgpu-core parity).
    let samp17 = [sampler_entry(0, ShaderStages::FRAGMENT, Some(17))];
    let err = validate_layout_entries(&samp17, Features::TEXTURE_BINDING_ARRAY, lim, "bgl")
        .unwrap_err();
    assert!(
        err.contains("max_binding_array_sampler_elements_per_shader_stage"),
        "{err}"
    );
    let mix = [
        tex_entry(0, ShaderStages::FRAGMENT, Some(56)),
        sampler_entry(1, ShaderStages::FRAGMENT, Some(9)),
    ];
    let err = validate_layout_entries(&mix, Features::TEXTURE_BINDING_ARRAY, lim, "bgl")
        .unwrap_err();
    assert!(
        err.contains("max_binding_array_elements_per_shader_stage"),
        "{err}"
    );

    // u32::MAX overflow guard: saturating u64 addition must reject cleanly without wrapping.
    let huge = [
        tex_entry(0, ShaderStages::COMPUTE, Some(u32::MAX)),
        tex_entry(1, ShaderStages::COMPUTE, Some(2)),
    ];
    assert!(
        validate_layout_entries(
            &huge,
            Features::TEXTURE_BINDING_ARRAY,
            BindingArrayLimits {
                max_elements_per_shader_stage: 1_000_000,
                max_sampler_elements_per_shader_stage: 1024,
            },
            "bgl"
        )
        .is_err()
    );

    // ShaderStages::NONE contributes 0 to every stage counter.
    let invisible = [tex_entry(0, ShaderStages::NONE, Some(4))];
    assert!(
        validate_layout_entries(
            &invisible,
            Features::TEXTURE_BINDING_ARRAY,
            BindingArrayLimits::default(),
            "bgl"
        )
        .is_ok()
    );

    // Multi-group pipeline layout sums per stage independently.
    let g0 = [tex_entry(0, ShaderStages::VERTEX, Some(40))];
    let g1 = [tex_entry(0, ShaderStages::FRAGMENT, Some(40))];
    let g2 = [tex_entry(0, ShaderStages::VERTEX, Some(25))];
    assert!(validate_pipeline_layout_entries([g0.as_slice(), g1.as_slice()], lim, "pl").is_ok());
    assert!(validate_pipeline_layout_entries([g0.as_slice(), g2.as_slice()], lim, "pl").is_err());
}

#[test]
fn array_and_single_binding_length_validation_matches_wgpu_core() {
    let exact = Features::TEXTURE_BINDING_ARRAY;
    let partial = exact | Features::PARTIALLY_BOUND_BINDING_ARRAY;

    // Exact match succeeds with or without PARTIALLY_BOUND_BINDING_ARRAY.
    assert!(validate_array_binding_len(exact, Some(nz(4)), 4, 0, "bg").is_ok());
    assert!(validate_array_binding_len(partial, Some(nz(4)), 4, 0, "bg").is_ok());

    // Partial array requires PARTIALLY_BOUND_BINDING_ARRAY.
    let err = validate_array_binding_len(exact, Some(nz(64)), 4, 0, "bg").unwrap_err();
    assert!(err.contains("PARTIALLY_BOUND_BINDING_ARRAY"), "{err}");
    assert!(validate_array_binding_len(partial, Some(nz(64)), 4, 0, "bg").is_ok());

    // Zero-length array is ALWAYS rejected (even with PARTIALLY_BOUND_BINDING_ARRAY).
    let err = validate_array_binding_len(partial, Some(nz(64)), 0, 0, "bg").unwrap_err();
    assert!(err.contains("at least one"), "{err}");

    // Oversized array is rejected even with PARTIALLY_BOUND_BINDING_ARRAY.
    let err = validate_array_binding_len(partial, Some(nz(4)), 5, 0, "bg").unwrap_err();
    assert!(err.contains("exceeding layout count 4"), "{err}");

    // Array passed to scalar layout (count: None) is rejected.
    let err = validate_array_binding_len(partial, None, 1, 0, "bg").unwrap_err();
    assert!(err.contains("single resource"), "{err}");

    // Scalar passed to array layout (count: Some) is rejected.
    assert!(validate_single_binding_expected(None, 0, "bg").is_ok());
    let err = validate_single_binding_expected(Some(nz(4)), 0, "bg").unwrap_err();
    assert!(err.contains("binding array of length 4"), "{err}");
}

#[test]
fn texture_and_buffer_array_element_validation() {
    let sampled_ty = tex_entry(0, ShaderStages::FRAGMENT, Some(2)).ty;
    let good_tex = TextureArrayElemInfo {
        format: TextureFormat::Rgba8Unorm,
        aspect: TextureAspect::All,
        dimension: TextureViewDimension::D2,
        sample_count: 1,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
    };
    assert!(validate_texture_array_element(&sampled_ty, good_tex, 0, 0, "bg").is_ok());
    assert!(
        validate_texture_array_element(
            &sampled_ty,
            TextureArrayElemInfo {
                usage: TextureUsages::RENDER_ATTACHMENT,
                ..good_tex
            },
            0,
            1,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_texture_array_element(
            &sampled_ty,
            TextureArrayElemInfo {
                dimension: TextureViewDimension::D2Array,
                ..good_tex
            },
            0,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_texture_array_element(
            &sampled_ty,
            TextureArrayElemInfo {
                sample_count: 4,
                ..good_tex
            },
            0,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_texture_array_element(
            &sampled_ty,
            TextureArrayElemInfo {
                format: TextureFormat::Depth24PlusStencil8,
                aspect: TextureAspect::All,
                ..good_tex
            },
            0,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_texture_array_element(
            &sampled_ty,
            TextureArrayElemInfo {
                format: TextureFormat::Depth24PlusStencil8,
                aspect: TextureAspect::DepthOnly,
                ..good_tex
            },
            0,
            0,
            "bg"
        )
        .is_ok()
    );

    let storage_ty = storage_tex_entry(1, ShaderStages::COMPUTE, TextureViewDimension::D2, Some(2)).ty;
    let good_st = TextureArrayElemInfo {
        usage: TextureUsages::STORAGE_BINDING,
        ..good_tex
    };
    assert!(validate_texture_array_element(&storage_ty, good_st, 1, 0, "bg").is_ok());
    assert!(
        validate_texture_array_element(
            &storage_ty,
            TextureArrayElemInfo {
                format: TextureFormat::Bgra8Unorm,
                ..good_st
            },
            1,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_texture_array_element(
            &storage_ty,
            TextureArrayElemInfo {
                sample_count: 4,
                ..good_st
            },
            1,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_texture_array_element(
            &sampler_entry(2, ShaderStages::FRAGMENT, Some(2)).ty,
            good_tex,
            2,
            0,
            "bg"
        )
        .is_err()
    );

    let storage_buf_ty = buf_entry(
        0,
        ShaderStages::COMPUTE,
        BufferBindingType::Storage { read_only: false },
        false,
        Some(16),
        Some(2),
    )
    .ty;
    assert_eq!(
        validate_buffer_array_element(&storage_buf_ty, BufferUsages::STORAGE, 64, 16, None, 0, 0, "bg")
            .unwrap(),
        48
    );
    assert_eq!(
        validate_buffer_array_element(
            &storage_buf_ty,
            BufferUsages::STORAGE,
            64,
            16,
            Some(nz64(32)),
            0,
            0,
            "bg"
        )
        .unwrap(),
        32
    );
    assert!(
        validate_buffer_array_element(&storage_buf_ty, BufferUsages::UNIFORM, 64, 0, None, 0, 0, "bg")
            .is_err()
    );
    assert!(
        validate_buffer_array_element(&storage_buf_ty, BufferUsages::STORAGE, 64, 64, None, 0, 0, "bg")
            .is_err()
    );
    assert!(
        validate_buffer_array_element(
            &storage_buf_ty,
            BufferUsages::STORAGE,
            64,
            u64::MAX - 4,
            Some(nz64(16)),
            0,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_buffer_array_element(
            &storage_buf_ty,
            BufferUsages::STORAGE,
            64,
            56,
            None,
            0,
            0,
            "bg"
        )
        .is_err()
    );
    assert!(
        validate_buffer_array_element(&sampled_ty, BufferUsages::STORAGE, 64, 0, None, 0, 0, "bg")
            .is_err()
    );
}

#[test]
fn argument_buffer_len_and_naga_size_count_helpers() {
    assert_eq!(argument_buffer_byte_len(0), None);
    assert_eq!(argument_buffer_byte_len(1), Some(8));
    assert_eq!(argument_buffer_byte_len(64), Some(512));
    assert_eq!(argument_buffer_byte_len(usize::MAX), None);
    assert_eq!(argument_buffer_byte_len((usize::MAX / 8) + 1), None);

    assert_eq!(binding_array_naga_count(0, 0), 1);
    assert_eq!(binding_array_naga_count(4, 0), 4);
    assert_eq!(binding_array_naga_count(0, 64), 64);
    assert_eq!(binding_array_naga_count(4, 64), 64);
    assert_eq!(binding_array_naga_count(16, 8), 16);
}
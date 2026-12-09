use wgpu::{
    AABB_GEOMETRY_MIN_STRIDE, AccelerationStructureFlags as AsFlags,
    AccelerationStructureGeometryFlags as GeoFlags, AccelerationStructureUpdateMode as UpdateMode,
    BindGroupLayoutEntry, BindingType, BlasAABBGeometrySizeDescriptor,
    BlasGeometrySizeDescriptors, BlasTriangleGeometrySizeDescriptor, BufferUsages,
    CreateBlasDescriptor, CreateTlasDescriptor, Features, IndexFormat, Limits, ShaderStages,
    VertexFormat,
};

use super::*;
use crate::features::{METAL_FEATURES, MetalCapabilities, metal_features};

fn rt_caps() -> MetalCapabilities {
    MetalCapabilities {
        apple1: true,
        apple2: true,
        apple3: true,
        apple6: true,
        apple9: true,
        mac2: true,
        metal3: true,
        supports_raytracing: true,
        msl_version: (3, 2),
        ..MetalCapabilities::default()
    }
}

fn tri_size(vertex_count: u32, index_count: Option<u32>) -> BlasTriangleGeometrySizeDescriptor {
    BlasTriangleGeometrySizeDescriptor {
        vertex_format: VertexFormat::Float32x3,
        vertex_count,
        index_format: index_count.map(|_| IndexFormat::Uint32),
        index_count,
        flags: GeoFlags::OPAQUE,
    }
}

fn aabb_size(primitive_count: u32) -> BlasAABBGeometrySizeDescriptor {
    BlasAABBGeometrySizeDescriptor { primitive_count, flags: GeoFlags::OPAQUE }
}

#[test]
fn ray_query_feature_and_limits_require_raytracing_and_msl_2_4() {
    assert!(METAL_FEATURES.contains(Features::EXPERIMENTAL_RAY_QUERY));
    assert!(!METAL_FEATURES.contains(Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN));
    assert!(!METAL_FEATURES.contains(Features::EXPERIMENTAL_RAY_TRACING_PIPELINES));
    assert!(!METAL_FEATURES.contains(Features::EXTENDED_ACCELERATION_STRUCTURE_VERTEX_FORMATS));

    let supported = rt_caps();
    assert!(supports_ray_query(supported));
    assert!(metal_features(supported).contains(Features::EXPERIMENTAL_RAY_QUERY));
    let lim = adapter_limits(supported);
    assert_eq!(lim.max_blas_primitive_count, MAX_BLAS_PRIMITIVE_COUNT);
    assert_eq!(lim.max_blas_geometry_count, MAX_BLAS_GEOMETRY_COUNT);
    assert_eq!(lim.max_tlas_instance_count, MAX_TLAS_INSTANCE_COUNT);
    assert_eq!(lim.max_acceleration_structures_per_shader_stage, MAX_ACCELERATION_STRUCTURES_PER_SHADER_STAGE);

    let no_rt = MetalCapabilities { supports_raytracing: false, ..supported };
    assert!(!supports_ray_query(no_rt));
    assert!(!metal_features(no_rt).contains(Features::EXPERIMENTAL_RAY_QUERY));
    assert_eq!(adapter_limits(no_rt), RayQueryLimits::ZERO);

    let msl_2_3 = MetalCapabilities { msl_version: (2, 3), ..supported };
    assert!(!supports_ray_query(msl_2_3));
    assert!(!metal_features(msl_2_3).contains(Features::EXPERIMENTAL_RAY_QUERY));
    assert_eq!(adapter_limits(msl_2_3), RayQueryLimits::ZERO);

    let msl_2_4 = MetalCapabilities { msl_version: (2, 4), ..supported };
    assert!(supports_ray_query(msl_2_4));
    assert!(metal_features(msl_2_4).contains(Features::EXPERIMENTAL_RAY_QUERY));
}

#[test]
fn clamp_for_device_zeroes_without_feature_and_clamps_to_hardware() {
    let hw = adapter_limits(rt_caps());
    let req = Limits {
        max_blas_primitive_count: u32::MAX,
        max_blas_geometry_count: 16,
        max_tlas_instance_count: u32::MAX,
        max_acceleration_structures_per_shader_stage: 64,
        ..Limits::default()
    };
    assert_eq!(RayQueryLimits::clamp_for_device(Features::empty(), &req, hw), RayQueryLimits::ZERO);
    let clamped = RayQueryLimits::clamp_for_device(Features::EXPERIMENTAL_RAY_QUERY, &req, hw);
    assert_eq!(clamped.max_blas_primitive_count, MAX_BLAS_PRIMITIVE_COUNT);
    assert_eq!(clamped.max_blas_geometry_count, 16);
    assert_eq!(clamped.max_tlas_instance_count, MAX_TLAS_INSTANCE_COUNT);
    assert_eq!(clamped.max_acceleration_structures_per_shader_stage, MAX_ACCELERATION_STRUCTURES_PER_SHADER_STAGE);
}

#[test]
fn bind_group_and_pipeline_layout_validation_enforce_features_and_stage_limits() {
    let entry = BindGroupLayoutEntry {
        binding: 0,
        visibility: ShaderStages::FRAGMENT | ShaderStages::COMPUTE,
        ty: BindingType::AccelerationStructure { vertex_return: false },
        count: None,
    };
    assert!(validate_bind_group_layout_entry(Features::empty(), &entry, "bgl").is_err());
    assert!(validate_bind_group_layout_entry(Features::EXPERIMENTAL_RAY_QUERY, &entry, "bgl").is_ok());

    let vertex_return_entry = BindGroupLayoutEntry {
        ty: BindingType::AccelerationStructure { vertex_return: true },
        ..entry
    };
    assert!(validate_bind_group_layout_entry(Features::EXPERIMENTAL_RAY_QUERY, &vertex_return_entry, "bgl").is_err());
    assert!(
        validate_bind_group_layout_entry(
            Features::EXPERIMENTAL_RAY_QUERY | Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN,
            &vertex_return_entry,
            "bgl",
        )
        .is_ok()
    );

    let limits = RayQueryLimits { max_acceleration_structures_per_shader_stage: 1, ..adapter_limits(rt_caps()) };
    assert!(validate_pipeline_layout_as_counts([&[entry][..]], limits, "pl").is_ok());
    let two = [entry, BindGroupLayoutEntry { binding: 1, ..entry }];
    let err = validate_pipeline_layout_as_counts([&two[..]], limits, "pl").unwrap_err();
    assert!(err.contains("exceeding limit 1"), "{err}");
}

#[test]
fn create_blas_and_tlas_validation_reject_missing_features_bad_flags_and_excess_counts() {
    let rq = Features::EXPERIMENTAL_RAY_QUERY;
    let limits = RayQueryLimits {
        max_blas_primitive_count: 100,
        max_blas_geometry_count: 2,
        max_tlas_instance_count: 4,
        max_acceleration_structures_per_shader_stage: 4,
    };
    let desc = CreateBlasDescriptor {
        label: Some("mesh"),
        flags: AsFlags::PREFER_FAST_TRACE,
        update_mode: UpdateMode::Build,
    };
    let ok_tris = BlasGeometrySizeDescriptors::Triangles { descriptors: vec![tri_size(9, None)] };
    assert!(validate_create_blas(Features::empty(), limits, &desc, &ok_tris).is_err());
    assert!(validate_create_blas(rq, limits, &desc, &ok_tris).is_ok());

    let vr_desc = CreateBlasDescriptor { flags: AsFlags::ALLOW_RAY_HIT_VERTEX_RETURN, ..desc.clone() };
    assert!(validate_create_blas(rq, limits, &vr_desc, &ok_tris).is_err());

    let mismatched_index = BlasGeometrySizeDescriptors::Triangles {
        descriptors: vec![BlasTriangleGeometrySizeDescriptor {
            index_count: Some(3),
            index_format: None,
            ..tri_size(3, None)
        }],
    };
    assert!(validate_create_blas(rq, limits, &desc, &mismatched_index).is_err());

    let bad_fmt = BlasGeometrySizeDescriptors::Triangles {
        descriptors: vec![BlasTriangleGeometrySizeDescriptor {
            vertex_format: VertexFormat::Float32x2,
            ..tri_size(3, None)
        }],
    };
    assert!(validate_create_blas(rq, limits, &desc, &bad_fmt).is_err());

    let too_many_geos = BlasGeometrySizeDescriptors::Triangles {
        descriptors: vec![tri_size(3, None), tri_size(3, None), tri_size(3, None)],
    };
    assert!(validate_create_blas(rq, limits, &desc, &too_many_geos).is_err());

    let too_many_verts = BlasGeometrySizeDescriptors::Triangles { descriptors: vec![tri_size(101, None)] };
    assert!(validate_create_blas(rq, limits, &desc, &too_many_verts).is_err());

    let ok_aabbs = BlasGeometrySizeDescriptors::AABBs { descriptors: vec![aabb_size(10)] };
    assert!(validate_create_blas(rq, limits, &desc, &ok_aabbs).is_ok());
    let too_many_aabbs = BlasGeometrySizeDescriptors::AABBs { descriptors: vec![aabb_size(101)] };
    assert!(validate_create_blas(rq, limits, &desc, &too_many_aabbs).is_err());

    let tlas_desc = CreateTlasDescriptor {
        label: Some("scene"),
        max_instances: 4,
        flags: AsFlags::PREFER_FAST_TRACE,
        update_mode: UpdateMode::Build,
    };
    assert!(validate_create_tlas(Features::empty(), limits, &tlas_desc).is_err());
    assert!(validate_create_tlas(rq, limits, &tlas_desc).is_ok());
    assert!(
        validate_create_tlas(rq, limits, &CreateTlasDescriptor { flags: AsFlags::USE_TRANSFORM, ..tlas_desc.clone() })
            .is_err()
    );
    assert!(
        validate_create_tlas(rq, limits, &CreateTlasDescriptor { max_instances: 5, ..tlas_desc })
            .is_err()
    );
}

#[test]
fn triangle_and_aabb_build_validation_catch_every_boundary_and_usage_error() {
    let created = tri_size(6, Some(6));
    let vbuf = BufferInfo { size: 6 * 12, usage: BufferUsages::BLAS_INPUT };
    let ibuf = BufferInfo { size: 6 * 4, usage: BufferUsages::BLAS_INPUT };
    let tbuf = BufferInfo { size: 64, usage: BufferUsages::BLAS_INPUT };

    let base = TriangleBuildCheck {
        blas_flags: AsFlags::USE_TRANSFORM,
        created: &created,
        build: &created,
        vertex_buf: vbuf,
        first_vertex: 0,
        vertex_stride: 12,
        index_buf: Some(ibuf),
        first_index: Some(0),
        transform_buf: Some(tbuf),
        transform_offset: Some(16),
        geometry_index: 0,
        label: "blas",
    };
    assert_eq!(
        validate_triangle_geometry_build(&base).unwrap(),
        ValidatedTriangleBuild {
            triangle_count: 2,
            vertex_offset: 0,
            vertex_stride: 12,
            index_offset: Some(0),
            index_format: Some(IndexFormat::Uint32),
            transform_offset: Some(16),
        }
    );

    assert!(validate_triangle_geometry_build(&TriangleBuildCheck { vertex_stride: 8, ..base }).is_err());
    assert!(validate_triangle_geometry_build(&TriangleBuildCheck { vertex_stride: 14, ..base }).is_err());
    assert!(
        validate_triangle_geometry_build(&TriangleBuildCheck {
            vertex_buf: BufferInfo { usage: BufferUsages::VERTEX, ..vbuf },
            ..base
        })
        .is_err()
    );
    assert!(validate_triangle_geometry_build(&TriangleBuildCheck { first_vertex: 1, ..base }).is_err());
    assert!(
        validate_triangle_geometry_build(&TriangleBuildCheck {
            build: &tri_size(6, Some(5)),
            ..base
        })
        .is_err()
    );
    assert!(validate_triangle_geometry_build(&TriangleBuildCheck { transform_offset: Some(8), ..base }).is_err());
    assert!(validate_triangle_geometry_build(&TriangleBuildCheck { transform_offset: Some(32), ..base }).is_err());
    assert!(validate_triangle_geometry_build(&TriangleBuildCheck { transform_buf: None, ..base }).is_err());
    assert!(
        validate_triangle_geometry_build(&TriangleBuildCheck { blas_flags: AsFlags::empty(), ..base }).is_err()
    );

    let created_aabb = aabb_size(2);
    let abuf = BufferInfo { size: 64, usage: BufferUsages::BLAS_INPUT };
    assert_eq!(
        validate_aabb_geometry_build(&created_aabb, &created_aabb, abuf, AABB_GEOMETRY_MIN_STRIDE, 8, 0, "aabb")
            .unwrap(),
        ValidatedAabbBuild { primitive_count: 2, byte_offset: 8, stride: 24 }
    );
    assert!(validate_aabb_geometry_build(&created_aabb, &created_aabb, abuf, 16, 0, 0, "aabb").is_err());
    assert!(validate_aabb_geometry_build(&created_aabb, &created_aabb, abuf, 28, 0, 0, "aabb").is_err());
    assert!(validate_aabb_geometry_build(&created_aabb, &created_aabb, abuf, 24, 4, 0, "aabb").is_err());
    assert!(validate_aabb_geometry_build(&created_aabb, &created_aabb, abuf, 24, 24, 0, "aabb").is_err());
    assert!(
        validate_aabb_geometry_build(
            &created_aabb,
            &created_aabb,
            BufferInfo { size: 64, usage: BufferUsages::STORAGE },
            24,
            0,
            0,
            "aabb",
        )
        .is_err()
    );
}

#[test]
fn refit_eligibility_instance_validation_and_indirect_descriptor_wire_format() {
    let shape_a = BlasGeometryShape::Triangles(vec![(4, GeoFlags::OPAQUE)]);
    let shape_b = BlasGeometryShape::Triangles(vec![(5, GeoFlags::OPAQUE)]);
    assert!(!can_refit_blas(AsFlags::ALLOW_UPDATE, UpdateMode::PreferUpdate, None, &shape_a));
    assert!(can_refit_blas(AsFlags::ALLOW_UPDATE, UpdateMode::PreferUpdate, Some(&shape_a), &shape_a));
    assert!(!can_refit_blas(AsFlags::ALLOW_UPDATE, UpdateMode::PreferUpdate, Some(&shape_a), &shape_b));
    assert!(!can_refit_blas(AsFlags::ALLOW_UPDATE, UpdateMode::Build, Some(&shape_a), &shape_a));
    assert!(!can_refit_blas(AsFlags::empty(), UpdateMode::PreferUpdate, Some(&shape_a), &shape_a));

    assert!(can_refit_tlas(AsFlags::ALLOW_UPDATE, UpdateMode::PreferUpdate, Some(&[10, 20]), &[10, 20]));
    assert!(!can_refit_tlas(AsFlags::ALLOW_UPDATE, UpdateMode::PreferUpdate, Some(&[10, 20]), &[10, 30]));
    assert!(!can_refit_tlas(AsFlags::ALLOW_UPDATE, UpdateMode::PreferUpdate, Some(&[]), &[]));

    assert!(validate_tlas_instance(MAX_TLAS_CUSTOM_DATA, 4, 4, "tlas").is_ok());
    assert!(validate_tlas_instance(MAX_TLAS_CUSTOM_DATA + 1, 1, 4, "tlas").is_err());
    assert!(validate_tlas_instance(0, 5, 4, "tlas").is_err());

    assert_eq!(align_scratch_size(0), Some(0));
    assert_eq!(align_scratch_size(1), Some(256));
    assert_eq!(align_scratch_size(256), Some(256));
    assert_eq!(align_scratch_size(257), Some(512));

    let transform = [
        1.0, 2.0, 3.0, 4.0, // row 0
        5.0, 6.0, 7.0, 8.0, // row 1
        9.0, 10.0, 11.0, 12.0, // row 2
    ];
    assert_eq!(
        pack_transform_row_major_to_mtl_columns(transform),
        [[1.0, 5.0, 9.0], [2.0, 6.0, 10.0], [3.0, 7.0, 11.0], [4.0, 8.0, 12.0]]
    );
    let raw = encode_indirect_instance_descriptor(transform, 0xAB, 0x0012_3456, 0x0102_0304_0506_0708);
    assert_eq!(raw.len(), INDIRECT_INSTANCE_DESCRIPTOR_BYTES);
    assert_eq!(f32::from_ne_bytes(raw[0..4].try_into().unwrap()), 1.0);
    assert_eq!(f32::from_ne_bytes(raw[4..8].try_into().unwrap()), 5.0);
    assert_eq!(f32::from_ne_bytes(raw[8..12].try_into().unwrap()), 9.0);
    assert_eq!(f32::from_ne_bytes(raw[36..40].try_into().unwrap()), 4.0);
    assert_eq!(f32::from_ne_bytes(raw[40..44].try_into().unwrap()), 8.0);
    assert_eq!(f32::from_ne_bytes(raw[44..48].try_into().unwrap()), 12.0);
    assert_eq!(u32::from_ne_bytes(raw[48..52].try_into().unwrap()), 0);
    assert_eq!(u32::from_ne_bytes(raw[52..56].try_into().unwrap()), 0xAB);
    assert_eq!(u32::from_ne_bytes(raw[56..60].try_into().unwrap()), 0);
    assert_eq!(u32::from_ne_bytes(raw[60..64].try_into().unwrap()), 0x0012_3456);
    assert_eq!(u64::from_ne_bytes(raw[64..72].try_into().unwrap()), 0x0102_0304_0506_0708);
}